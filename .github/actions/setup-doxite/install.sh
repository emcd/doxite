#!/usr/bin/env bash
set -euo pipefail
unset CDPATH

REPO='emcd/doxite'
SIGNER_WORKFLOW='emcd/doxite/.github/workflows/releaser.yaml'
CHECKSUMS_ASSET='SHA256SUMS.txt'
BUNDLE_ASSET='doxite-provenance.sigstore.json'

STAGING_DIR=''
TMP_BIN=''

die() {
  local msg="$*"
  msg="${msg//$'\r'/ }"
  msg="${msg//$'\n'/ }"
  printf 'setup-doxite: error: %s\n' "${msg}" >&2
  exit 1
}

cleanup() {
  if [[ -n "${TMP_BIN}" ]]; then
    rm -f -- "${TMP_BIN}" || true
  fi
  if [[ -n "${STAGING_DIR}" && -d "${STAGING_DIR}" ]]; then
    rm -rf -- "${STAGING_DIR}" || true
  fi
}
trap cleanup EXIT

has_line_break() {
  local value="$1"
  [[ "${value}" == *$'\n'* || "${value}" == *$'\r'* ]]
}

validate_semver() {
  local LC_ALL=C
  local value="$1"
  local semver_re='^v?(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-(0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*)(\.(0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*))*)?(\+[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$'
  if [[ -z "${value}" ]] || has_line_break "${value}"; then
    return 1
  fi
  [[ "${value}" =~ ${semver_re} ]]
}

resolve_target_triple() {
  local os="$1"
  local arch="$2"
  case "${os}:${arch}" in
    Linux:X64)    printf '%s\n' 'x86_64-unknown-linux-gnu' ;;
    Linux:ARM64)  printf '%s\n' 'aarch64-unknown-linux-gnu' ;;
    macOS:X64)    printf '%s\n' 'x86_64-apple-darwin' ;;
    macOS:ARM64)  printf '%s\n' 'aarch64-apple-darwin' ;;
    *)
      die "unsupported runner platform (supported: Linux/macOS on X64/ARM64)"
      ;;
  esac
}

resolve_physical_dir() {
  local dir_path="$1"
  local raw_resolved=''
  raw_resolved="$(cd -- "${dir_path}" && pwd -P && printf 'X')" \
    || die "failed to resolve physical directory"
  if [[ "${raw_resolved}" != *$'\nX' ]]; then
    die "failed to parse resolved physical directory"
  fi
  local resolved="${raw_resolved%$'\nX'}"
  if [[ "${resolved}" != /* ]] || has_line_break "${resolved}"; then
    die "resolved directory is not a valid absolute single-line path"
  fi
  printf '%s\n' "${resolved}"
}

extract_expected_sha256() {
  local LC_ALL=C
  local checksums_file="$1"
  local target_asset="$2"
  local entry_re='^([0-9A-Fa-f]{64}) [ *](.+)$'
  local expected=''
  local matches=0
  local raw_line=''
  local line=''
  while IFS= read -r raw_line || [[ -n "${raw_line}" ]]; do
    line="${raw_line%$'\r'}"
    if [[ "${line}" =~ ${entry_re} ]]; then
      if [[ "${BASH_REMATCH[2]}" == "${target_asset}" ]]; then
        expected="${BASH_REMATCH[1]}"
        matches=$((matches + 1))
      fi
    elif [[ "${line}" == *" ${target_asset}" || "${line}" == *" *${target_asset}" ]]; then
      die "malformed SHA256SUMS.txt entry for ${target_asset}"
    fi
  done < "${checksums_file}"
  if (( matches != 1 )); then
    die "expected exactly 1 SHA256SUMS.txt entry for ${target_asset}, found ${matches}"
  fi
  local normalized=''
  normalized="$(printf '%s\n' "${expected}" | tr '[:upper:]' '[:lower:]')" \
    || die "failed to normalize expected SHA-256 digest"
  printf '%s\n' "${normalized}"
}

compute_actual_sha256() {
  local LC_ALL=C
  local file_path="$1"
  local raw_out=''
  local digest=''
  local hex_re='^[0-9a-f]{64}$'
  if command -v sha256sum >/dev/null 2>&1; then
    raw_out="$(sha256sum < "${file_path}")" \
      || die "sha256sum exited non-zero for ${file_path}"
  elif command -v shasum >/dev/null 2>&1; then
    raw_out="$(shasum -a 256 < "${file_path}")" \
      || die "shasum exited non-zero for ${file_path}"
  else
    die "neither sha256sum nor shasum is available on PATH"
  fi
  digest="$(printf '%s\n' "${raw_out}" | awk '{ print $1 }' | tr '[:upper:]' '[:lower:]')" \
    || die "failed to process SHA-256 digest for ${file_path}"
  if ! [[ "${digest}" =~ ${hex_re} ]]; then
    die "failed to parse SHA-256 digest for ${file_path}"
  fi
  printf '%s\n' "${digest}"
}

verify_attestation() {
  local subject_path="$1"
  local bundle_path="$2"
  local release_tag="$3"
  gh attestation verify "${subject_path}" \
    --bundle "${bundle_path}" \
    --repo "${REPO}" \
    --signer-workflow "${SIGNER_WORKFLOW}" \
    --source-ref "refs/tags/${release_tag}" \
    --deny-self-hosted-runners
}

main() {
  local raw_version="${DOXITE_VERSION:-}"
  if ! validate_semver "${raw_version}"; then
    die "invalid exact SemVer 2.0.0 version input"
  fi
  local normalized_version="${raw_version#v}"
  local release_tag="v${normalized_version}"

  local runner_os="${RUNNER_OS:-}"
  local runner_arch="${RUNNER_ARCH:-}"
  local target_triple
  target_triple="$(resolve_target_triple "${runner_os}" "${runner_arch}")" \
    || exit 1
  local binary_asset="doxite-${target_triple}"

  local install_base="${RUNNER_TOOL_CACHE:-${RUNNER_TEMP:-/tmp}}"
  if [[ -z "${install_base}" ]]; then
    die "install base directory is empty"
  fi
  local raw_install_dir="${install_base}/doxite/${normalized_version}/${target_triple}/bin"
  if has_line_break "${raw_install_dir}"; then
    die "install directory path contains forbidden line break"
  fi

  local github_path_file="${GITHUB_PATH:-}"
  local github_output_file="${GITHUB_OUTPUT:-}"
  if [[ -z "${github_path_file}" ]]; then
    die "GITHUB_PATH is not set"
  fi
  if [[ -z "${github_output_file}" ]]; then
    die "GITHUB_OUTPUT is not set"
  fi

  if ! command -v gh >/dev/null 2>&1; then
    die "gh CLI is not available on PATH"
  fi

  local stage_root="${TMPDIR:-/tmp}"
  if [[ -n "${RUNNER_TEMP:-}" && -d "${RUNNER_TEMP}" ]] && ! has_line_break "${RUNNER_TEMP}"; then
    stage_root="${RUNNER_TEMP}"
  fi
  local raw_staging_dir
  raw_staging_dir="$(mktemp -d "${stage_root%/}/setup-doxite.XXXXXX")"
  STAGING_DIR="${raw_staging_dir}"
  local resolved_staging_dir
  resolved_staging_dir="$(resolve_physical_dir "${raw_staging_dir}")" || exit 1
  STAGING_DIR="${resolved_staging_dir}"

  gh release download \
    --repo "${REPO}" \
    --dir "${STAGING_DIR}" \
    --pattern "${binary_asset}" \
    --pattern "${CHECKSUMS_ASSET}" \
    --pattern "${BUNDLE_ASSET}" \
    -- "${release_tag}"

  local binary_path="${STAGING_DIR}/${binary_asset}"
  local checksums_path="${STAGING_DIR}/${CHECKSUMS_ASSET}"
  local bundle_path="${STAGING_DIR}/${BUNDLE_ASSET}"
  local asset_path=''
  for asset_path in "${binary_path}" "${checksums_path}" "${bundle_path}"; do
    if [[ -L "${asset_path}" || ! -f "${asset_path}" ]]; then
      die "downloaded asset is missing or not a regular file: ${asset_path}"
    fi
  done

  local expected_sha256 actual_sha256
  expected_sha256="$(extract_expected_sha256 "${checksums_path}" "${binary_asset}")" \
    || exit 1
  actual_sha256="$(compute_actual_sha256 "${binary_path}")" || exit 1
  if [[ "${actual_sha256}" != "${expected_sha256}" ]]; then
    die "SHA-256 mismatch for ${binary_asset}: expected ${expected_sha256}, got ${actual_sha256}"
  fi

  verify_attestation "${checksums_path}" "${bundle_path}" "${release_tag}"
  verify_attestation "${binary_path}" "${bundle_path}" "${release_tag}"

  mkdir -p -- "${raw_install_dir}"
  local install_dir
  install_dir="$(resolve_physical_dir "${raw_install_dir}")" || exit 1

  local target_bin="${install_dir}/doxite"
  if [[ -d "${target_bin}" ]]; then
    die "install target is an existing directory or directory symlink: ${target_bin}"
  fi

  TMP_BIN="$(mktemp "${install_dir}/.doxite.XXXXXX")"
  cp -- "${binary_path}" "${TMP_BIN}"
  chmod 0755 -- "${TMP_BIN}"

  local help_output
  help_output="$("${TMP_BIN}" update --help)" \
    || die "smoke check failed: doxite update --help exited non-zero"
  if [[ "${help_output}" != *"--configuration"* || "${help_output}" != *"--legacy-inventory"* ]]; then
    die "smoke check failed: doxite update --help missing expected flags"
  fi

  if [[ -d "${target_bin}" ]]; then
    die "install target became a directory before promotion: ${target_bin}"
  fi
  mv -f -- "${TMP_BIN}" "${target_bin}"
  TMP_BIN=''

  if [[ -L "${target_bin}" || ! -f "${target_bin}" || ! -x "${target_bin}" ]]; then
    die "installed target is not an executable regular file: ${target_bin}"
  fi

  printf '%s\n' "${install_dir}" >> "${github_path_file}"
  {
    printf 'location=%s\n' "${target_bin}"
    printf 'version=%s\n' "${normalized_version}"
  } >> "${github_output_file}"
}

main "$@"
