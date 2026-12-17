#!/usr/bin/env bash
set -euo pipefail
unset CDPATH

REPO='emcd/doxite'
SIGNER_WORKFLOW='emcd/doxite/.github/workflows/releaser.yaml'
CHECKSUMS_ASSET='SHA256SUMS.txt'
BUNDLE_ASSET='doxite-provenance.sigstore.json'

STAGING_DIR=''
TMP_STAGE_DIR=''

die() {
  local msg="$*"
  msg="${msg//$'\r'/ }"
  msg="${msg//$'\n'/ }"
  printf 'setup-doxite: error: %s\n' "${msg}" >&2
  exit 1
}

cleanup() {
  if [[ -n "${TMP_STAGE_DIR}" && -d "${TMP_STAGE_DIR}" ]]; then
    rm -rf -- "${TMP_STAGE_DIR}" || true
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
    Linux:X64)     printf '%s\n' 'x86_64-unknown-linux-gnu' ;;
    Linux:ARM64)   printf '%s\n' 'aarch64-unknown-linux-gnu' ;;
    macOS:X64)     printf '%s\n' 'x86_64-apple-darwin' ;;
    macOS:ARM64)   printf '%s\n' 'aarch64-apple-darwin' ;;
    Windows:X64)   printf '%s\n' 'x86_64-pc-windows-msvc' ;;
    Windows:ARM64) printf '%s\n' 'aarch64-pc-windows-msvc' ;;
    *)
      die "unsupported runner platform (supported: Linux/macOS/Windows on X64/ARM64)"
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

to_windows_path() {
  local LC_ALL=C
  local input_path="$1"
  local raw_win=''
  raw_win="$(cygpath -w -- "${input_path}" && printf 'X')" \
    || die "cygpath -w failed to convert path"
  if [[ "${raw_win}" != *$'\nX' ]]; then
    die "failed to parse cygpath -w output"
  fi
  local win_path="${raw_win%$'\nX'}"
  if has_line_break "${win_path}"; then
    die "converted Windows path contains forbidden line break"
  fi
  local drive_re='^[A-Za-z]:[\]'
  local unc_re='^[\][\][^\]+[\][^\]+'
  if ! [[ "${win_path}" =~ ${drive_re} || "${win_path}" =~ ${unc_re} ]]; then
    die "converted Windows path is not a valid absolute drive or UNC path"
  fi
  printf '%s\n' "${win_path}"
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
  local bin_name='doxite'
  if [[ "${runner_os}" == "Windows" ]]; then
    binary_asset="${binary_asset}.exe"
    bin_name='doxite.exe'
  fi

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

  if [[ "${runner_os}" == "Windows" ]]; then
    if ! command -v cygpath >/dev/null 2>&1; then
      die "cygpath is required on Windows runners but is not available on PATH"
    fi
  fi

  if ! command -v gh >/dev/null 2>&1; then
    die "gh CLI is not available on PATH"
  fi

  local stage_root="${TMPDIR:-/tmp}"
  if [[ -n "${RUNNER_TEMP:-}" && -d "${RUNNER_TEMP}" ]] && ! has_line_break "${RUNNER_TEMP}"; then
    stage_root="${RUNNER_TEMP}"
  fi
  stage_root="$(resolve_physical_dir "${stage_root}")" || exit 1
  local raw_staging_dir
  raw_staging_dir="$(mktemp -d "${stage_root%/}/setup-doxite.XXXXXX")"
  STAGING_DIR="${raw_staging_dir}"
  local resolved_staging_dir
  resolved_staging_dir="$(resolve_physical_dir "${raw_staging_dir}")" || exit 1
  STAGING_DIR="${resolved_staging_dir}"

  local gh_staging_dir="${STAGING_DIR}"
  if [[ "${runner_os}" == "Windows" ]]; then
    gh_staging_dir="$(to_windows_path "${STAGING_DIR}")" || exit 1
  fi

  gh release download \
    --repo "${REPO}" \
    --dir "${gh_staging_dir}" \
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

  local gh_checksums_path="${checksums_path}"
  local gh_binary_path="${binary_path}"
  local gh_bundle_path="${bundle_path}"
  if [[ "${runner_os}" == "Windows" ]]; then
    gh_checksums_path="$(to_windows_path "${checksums_path}")" || exit 1
    gh_binary_path="$(to_windows_path "${binary_path}")" || exit 1
    gh_bundle_path="$(to_windows_path "${bundle_path}")" || exit 1
  fi

  verify_attestation "${gh_checksums_path}" "${gh_bundle_path}" "${release_tag}"
  verify_attestation "${gh_binary_path}" "${gh_bundle_path}" "${release_tag}"

  mkdir -p -- "${raw_install_dir}"
  local install_dir
  install_dir="$(resolve_physical_dir "${raw_install_dir}")" || exit 1

  local target_bin="${install_dir}/${bin_name}"
  if [[ -d "${target_bin}" ]]; then
    die "install target is an existing directory or directory symlink: ${target_bin}"
  fi

  local output_install_dir="${install_dir}"
  local output_target_bin="${target_bin}"
  if [[ "${runner_os}" == "Windows" ]]; then
    output_install_dir="$(to_windows_path "${install_dir}")" || exit 1
    output_target_bin="$(to_windows_path "${target_bin}")" || exit 1
  fi

  TMP_STAGE_DIR="$(mktemp -d "${install_dir}/.doxite-stage.XXXXXX")"
  local staged_bin="${TMP_STAGE_DIR}/${bin_name}"
  cp -- "${binary_path}" "${staged_bin}"
  chmod 0755 "${staged_bin}"

  local help_output
  help_output="$("${staged_bin}" update --help)" \
    || die "smoke check failed: doxite update --help exited non-zero"
  if [[ "${help_output}" != *"--configuration"* || "${help_output}" != *"--legacy-inventory"* ]]; then
    die "smoke check failed: doxite update --help missing expected flags"
  fi

  if [[ -d "${target_bin}" ]]; then
    die "install target became a directory before promotion: ${target_bin}"
  fi
  mv -f -- "${staged_bin}" "${target_bin}"
  rm -rf -- "${TMP_STAGE_DIR}"
  TMP_STAGE_DIR=''

  if [[ -L "${target_bin}" || ! -f "${target_bin}" || ! -x "${target_bin}" ]]; then
    die "installed target is not an executable regular file: ${target_bin}"
  fi

  printf '%s\n' "${output_install_dir}" >> "${github_path_file}"
  {
    printf 'location=%s\n' "${output_target_bin}"
    printf 'version=%s\n' "${normalized_version}"
  } >> "${github_output_file}"
}

main "$@"
