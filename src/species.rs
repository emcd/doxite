//! Multi-language artifact species declarations and coverage extraction.

use std::{fs, path::Path};

use indexmap::IndexMap;
use quick_xml::{Reader, events::Event};
use serde::{Deserialize, Serialize};

use crate::{
    error::{DoxiteError, DoxiteResult},
    namespace::{is_reserved_dos_device_name, validate_windows_safe_segment},
};

/// Functional role of an artifact species on the releases page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SpeciesRole {
    /// Generated documentation tree (e.g., Sphinx HTML or rustdoc).
    Documentation,
    /// Coverage report directory (e.g., pytest-cov or cargo-llvm-cov).
    Coverage,
}

impl SpeciesRole {
    /// Parses a TOML species `role` string.
    ///
    /// # Errors
    ///
    /// Returns [`DoxiteError::SpeciesInvalidity`] on unknown roles.
    pub fn parse(species: &str, value: &str) -> DoxiteResult<Self> {
        match value {
            "documentation" => Ok(Self::Documentation),
            "coverage" => Ok(Self::Coverage),
            other => Err(DoxiteError::SpeciesInvalidity {
                species: species.to_string(),
                reason: format!(
                    "invalid role '{other}' \
                     (expected 'documentation' or 'coverage')"
                ),
            }),
        }
    }

    /// Returns the default link label for this role.
    #[must_use]
    pub fn default_label(self) -> &'static str {
        match self {
            Self::Documentation => "Docs",
            Self::Coverage => "Coverage",
        }
    }
}

/// Supported machine-readable coverage report formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CoverageReportFormat {
    /// Cobertura XML report (e.g., `coverage.xml`).
    CoberturaXml,
    /// LCOV tracefile report (e.g., `lcov.info`).
    Lcov,
}

impl CoverageReportFormat {
    /// Parses a TOML `report-format` string.
    ///
    /// # Errors
    ///
    /// Returns [`DoxiteError::SpeciesInvalidity`] on unknown formats.
    pub fn parse(species: &str, value: &str) -> DoxiteResult<Self> {
        match value {
            "cobertura-xml" => Ok(Self::CoberturaXml),
            "lcov" => Ok(Self::Lcov),
            other => Err(DoxiteError::SpeciesInvalidity {
                species: species.to_string(),
                reason: format!(
                    "invalid report-format '{other}' \
                     (expected 'cobertura-xml' or 'lcov')"
                ),
            }),
        }
    }
}

/// Validated declaration for one artifact species.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeciesSpec {
    /// Kebab-case identifier recorded in `versions.json` and directory names.
    pub id: String,
    /// Documentation or coverage role.
    pub role: SpeciesRole,
    /// Relative directory under `.auxiliary/artifacts/`.
    pub source: String,
    /// Relative HTML entry page inside `<version>/<id>/`.
    pub entry: String,
    /// Display link label rendered on `index.html`.
    pub label: String,
    /// Optional relative coverage report file inside `<source>/`.
    pub report: Option<String>,
    /// Format of `report` when `report` is present.
    pub report_format: Option<CoverageReportFormat>,
}

/// Map of species identifier to validated [`SpeciesSpec`].
pub type SpeciesMap = IndexMap<String, SpeciesSpec>;

/// Returns the built-in default Python and Rust artifact species.
///
/// Order preserves legacy `emcdproj` output (`coverage-pytest`, `sphinx-html`)
/// for Python repositories while enabling zero-config Rust support
/// (`coverage-llvm-cov`, `rustdoc`).
#[must_use]
pub fn default_species() -> SpeciesMap {
    let mut map = IndexMap::new();
    map.insert(
        "coverage-pytest".to_string(),
        SpeciesSpec {
            id: "coverage-pytest".to_string(),
            role: SpeciesRole::Coverage,
            source: "coverage-pytest".to_string(),
            entry: "index.html".to_string(),
            label: "Coverage".to_string(),
            report: Some("coverage.xml".to_string()),
            report_format: Some(CoverageReportFormat::CoberturaXml),
        },
    );
    map.insert(
        "sphinx-html".to_string(),
        SpeciesSpec {
            id: "sphinx-html".to_string(),
            role: SpeciesRole::Documentation,
            source: "sphinx-html".to_string(),
            entry: "index.html".to_string(),
            label: "Docs".to_string(),
            report: None,
            report_format: None,
        },
    );
    map.insert(
        "coverage-llvm-cov".to_string(),
        SpeciesSpec {
            id: "coverage-llvm-cov".to_string(),
            role: SpeciesRole::Coverage,
            source: "coverage-llvm-cov".to_string(),
            entry: "index.html".to_string(),
            label: "Coverage".to_string(),
            report: Some("lcov.info".to_string()),
            report_format: Some(CoverageReportFormat::Lcov),
        },
    );
    map.insert(
        "rustdoc".to_string(),
        SpeciesSpec {
            id: "rustdoc".to_string(),
            role: SpeciesRole::Documentation,
            source: "rustdoc".to_string(),
            entry: "index.html".to_string(),
            label: "Docs".to_string(),
            report: None,
            report_format: None,
        },
    );
    map
}

/// Validates a species identifier as a safe single kebab-case component.
///
/// # Errors
///
/// Returns [`DoxiteError::SpeciesInvalidity`] if `id` is empty, contains
/// separators or traversal, or is not lowercase kebab-case.
pub fn validate_species_id(id: &str) -> DoxiteResult<()> {
    if id.is_empty() {
        return Err(DoxiteError::SpeciesInvalidity {
            species: id.to_string(),
            reason: "empty species identifier".to_string(),
        });
    }
    if id.starts_with('/')
        || id.starts_with('\\')
        || id.contains('/')
        || id.contains('\\')
        || id.contains("..")
        || id.starts_with('.')
    {
        return Err(DoxiteError::SpeciesInvalidity {
            species: id.to_string(),
            reason: "path traversal rejected in species identifier"
                .to_string(),
        });
    }
    let mut chars = id.chars();
    let valid_first = chars
        .next()
        .is_some_and(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit());
    let valid_rest = chars
        .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-');
    if !valid_first || !valid_rest {
        return Err(DoxiteError::SpeciesInvalidity {
            species: id.to_string(),
            reason: "species identifier must be kebab-case".to_string(),
        });
    }
    if is_reserved_dos_device_name(id) {
        return Err(DoxiteError::SpeciesInvalidity {
            species: id.to_string(),
            reason: format!(
                "reserved Windows device name '{id}' rejected in species \
                 identifier"
            ),
        });
    }
    Ok(())
}

/// Validates a relative path declared inside a `[species.<id>]` entry.
///
/// # Errors
///
/// Returns [`DoxiteError::SpeciesInvalidity`] if `relative` is empty,
/// absolute, contains `..` components, or contains NUL bytes.
pub fn validate_species_relative_path(
    species: &str,
    field: &str,
    relative: &str,
) -> DoxiteResult<String> {
    if relative.is_empty() {
        return Err(DoxiteError::SpeciesInvalidity {
            species: species.to_string(),
            reason: format!("empty '{field}' path"),
        });
    }
    if relative.starts_with('/')
        || relative.starts_with('\\')
        || relative.contains('\0')
    {
        return Err(DoxiteError::SpeciesInvalidity {
            species: species.to_string(),
            reason: format!("absolute or invalid '{field}' path rejected"),
        });
    }
    let normalized = relative.replace('\\', "/");
    for segment in normalized.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(DoxiteError::SpeciesInvalidity {
                species: species.to_string(),
                reason: format!("traversal or invalid segment in '{field}'"),
            });
        }
        validate_windows_safe_segment(segment).map_err(|reason| {
            DoxiteError::SpeciesInvalidity {
                species: species.to_string(),
                reason: format!("invalid '{field}' segment: {reason}"),
            }
        })?;
    }
    Ok(normalized)
}

/// Parses and validates a `[species]` TOML table.
///
/// # Errors
///
/// Returns [`DoxiteError::SpeciesInvalidity`] if any species identifier,
/// field, path, or coverage report configuration is invalid.
pub fn parse_species_table(table: &toml::Table) -> DoxiteResult<SpeciesMap> {
    if table.is_empty() {
        return Err(DoxiteError::SpeciesInvalidity {
            species: "species".to_string(),
            reason: "empty '[species]' table".to_string(),
        });
    }
    let mut result = IndexMap::with_capacity(table.len());
    for (id, value) in table {
        validate_species_id(id)?;
        let Some(entry_table) = value.as_table() else {
            return Err(DoxiteError::SpeciesInvalidity {
                species: id.clone(),
                reason: "species entry must be a TOML table".to_string(),
            });
        };
        let spec = parse_one_species(id, entry_table)?;
        result.insert(id.clone(), spec);
    }
    Ok(result)
}

fn parse_one_species(
    id: &str,
    table: &toml::Table,
) -> DoxiteResult<SpeciesSpec> {
    for key in table.keys() {
        if !matches!(
            key.as_str(),
            "role" | "source" | "entry" | "label" | "report" | "report-format"
        ) {
            return Err(DoxiteError::SpeciesInvalidity {
                species: id.to_string(),
                reason: format!("unknown species key '{key}'"),
            });
        }
    }
    let role_str = required_str(table, id, "role")?;
    let role = SpeciesRole::parse(id, role_str)?;
    let source = match optional_str(table, id, "source")? {
        Some(value) => validate_species_relative_path(id, "source", value)?,
        None => id.to_string(),
    };
    let entry = match optional_str(table, id, "entry")? {
        Some(value) => validate_species_relative_path(id, "entry", value)?,
        None => "index.html".to_string(),
    };
    let label = match optional_str(table, id, "label")? {
        Some(value) if !value.trim().is_empty() => value.to_string(),
        Some(_) => {
            return Err(DoxiteError::SpeciesInvalidity {
                species: id.to_string(),
                reason: "empty 'label'".to_string(),
            });
        },
        None => role.default_label().to_string(),
    };
    let report = match optional_str(table, id, "report")? {
        Some(value) => {
            Some(validate_species_relative_path(id, "report", value)?)
        },
        None => None,
    };
    let report_format = match optional_str(table, id, "report-format")? {
        Some(value) => Some(CoverageReportFormat::parse(id, value)?),
        None => None,
    };

    if report.is_some() && role != SpeciesRole::Coverage {
        return Err(DoxiteError::SpeciesInvalidity {
            species: id.to_string(),
            reason: "'report' is only valid for coverage species".to_string(),
        });
    }
    if report.is_some() && report_format.is_none() {
        return Err(DoxiteError::SpeciesInvalidity {
            species: id.to_string(),
            reason: "'report-format' is required when 'report' is set"
                .to_string(),
        });
    }
    if report.is_none() && report_format.is_some() {
        return Err(DoxiteError::SpeciesInvalidity {
            species: id.to_string(),
            reason: "'report' is required when 'report-format' is set"
                .to_string(),
        });
    }

    Ok(SpeciesSpec {
        id: id.to_string(),
        role,
        source,
        entry,
        label,
        report,
        report_format,
    })
}

fn required_str<'a>(
    table: &'a toml::Table,
    species: &str,
    key: &str,
) -> DoxiteResult<&'a str> {
    let Some(value) = table.get(key) else {
        return Err(DoxiteError::SpeciesInvalidity {
            species: species.to_string(),
            reason: format!("missing '{key}'"),
        });
    };
    value
        .as_str()
        .ok_or_else(|| DoxiteError::SpeciesInvalidity {
            species: species.to_string(),
            reason: format!("'{key}' must be a string"),
        })
}

fn optional_str<'a>(
    table: &'a toml::Table,
    species: &str,
    key: &str,
) -> DoxiteResult<Option<&'a str>> {
    let Some(value) = table.get(key) else {
        return Ok(None);
    };
    value
        .as_str()
        .map(Some)
        .ok_or_else(|| DoxiteError::SpeciesInvalidity {
            species: species.to_string(),
            reason: format!("'{key}' must be a string"),
        })
}

/// Extracts integer line coverage (`0..=100`) from a Cobertura XML file.
///
/// Uses `quick-xml` without external entity resolution (XXE-safe) and reads
/// the root element's `line-rate` attribute.
///
/// # Errors
///
/// Returns [`DoxiteError::CoverageExtraction`] if the file is missing,
/// unreadable, malformed XML, missing `line-rate`, or out of `[0.0, 1.0]`.
pub fn extract_cobertura_coverage(path: &Path) -> DoxiteResult<u8> {
    let bytes =
        fs::read(path).map_err(|error| DoxiteError::CoverageExtraction {
            path: path.to_path_buf(),
            reason: format!("cannot read Cobertura XML: {error}"),
        })?;
    let mut reader = Reader::from_reader(bytes.as_slice());
    let mut buf = Vec::new();
    let mut root_rate: Option<String> = None;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(element) | Event::Empty(element)) => {
                for attr in element.attributes() {
                    let attr = attr.map_err(|error| {
                        DoxiteError::CoverageExtraction {
                            path: path.to_path_buf(),
                            reason: format!(
                                "malformed XML attribute: {error}"
                            ),
                        }
                    })?;
                    if attr.key.as_ref() == b"line-rate" {
                        let raw = attr
                            .normalized_value(
                                quick_xml::XmlVersion::Implicit1_0,
                            )
                            .map_err(|error| {
                                DoxiteError::CoverageExtraction {
                                    path: path.to_path_buf(),
                                    reason: format!(
                                        "cannot decode line-rate attribute: \
                                     {error}"
                                    ),
                                }
                            })?;
                        root_rate = Some(raw.into_owned());
                        break;
                    }
                }
                break;
            },
            Ok(Event::Eof) => {
                return Err(DoxiteError::CoverageExtraction {
                    path: path.to_path_buf(),
                    reason: "empty XML document".to_string(),
                });
            },
            Ok(_) => {},
            Err(error) => {
                return Err(DoxiteError::CoverageExtraction {
                    path: path.to_path_buf(),
                    reason: format!("malformed XML: {error}"),
                });
            },
        }
        buf.clear();
    }

    let rate_text = root_rate
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| DoxiteError::CoverageExtraction {
            path: path.to_path_buf(),
            reason: "missing 'line-rate' attribute on root element"
                .to_string(),
        })?;
    let rate: f64 = rate_text.trim().parse().map_err(|error| {
        DoxiteError::CoverageExtraction {
            path: path.to_path_buf(),
            reason: format!("invalid line-rate '{rate_text}': {error}"),
        }
    })?;
    if !rate.is_finite() || !(0.0..=1.0).contains(&rate) {
        return Err(DoxiteError::CoverageExtraction {
            path: path.to_path_buf(),
            reason: format!("line-rate '{rate_text}' out of range [0.0, 1.0]"),
        });
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let percent = (rate * 100.0).floor() as u8;
    Ok(percent)
}

/// Extracts integer line coverage (`0..=100`) from an LCOV tracefile.
///
/// Enforces strict record structure: non-empty `SF:`, numeric `DA:<line>,<hits>`
/// with at least one `DA:` per record, every record terminated by
/// `end_of_record`, and non-zero total instrumented lines.
///
/// # Errors
///
/// Returns [`DoxiteError::CoverageExtraction`] if the file is missing,
/// unreadable, empty, unclosed, malformed, or reports zero instrumented lines.
pub fn extract_lcov_coverage(path: &Path) -> DoxiteResult<u8> {
    let content = fs::read_to_string(path).map_err(|error| {
        DoxiteError::CoverageExtraction {
            path: path.to_path_buf(),
            reason: format!("cannot read lcov report: {error}"),
        }
    })?;
    let mut in_record = false;
    let mut record_da_count: u64 = 0;
    let mut record_count: u64 = 0;
    let mut total_lines: u64 = 0;
    let mut hit_lines: u64 = 0;

    for (index, raw_line) in content.lines().enumerate() {
        let line_no = index + 1;
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(source_file) = line.strip_prefix("SF:") {
            if in_record {
                return Err(lcov_error(
                    path,
                    line_no,
                    "new SF: record started before end_of_record",
                ));
            }
            if source_file.trim().is_empty() {
                return Err(lcov_error(
                    path,
                    line_no,
                    "empty SF: source path",
                ));
            }
            in_record = true;
            record_da_count = 0;
        } else if let Some(da_body) = line.strip_prefix("DA:") {
            if !in_record {
                return Err(lcov_error(
                    path,
                    line_no,
                    "DA: outside SF: record",
                ));
            }
            let mut parts = da_body.split(',');
            let line_num = parts.next().ok_or_else(|| {
                lcov_error(path, line_no, "missing DA: line")
            })?;
            let hits_str = parts.next().ok_or_else(|| {
                lcov_error(path, line_no, "missing DA: hits")
            })?;
            let _parsed_line: u64 = line_num.parse().map_err(|_| {
                lcov_error(path, line_no, "non-numeric DA: line number")
            })?;
            let hits: u64 = hits_str.parse().map_err(|_| {
                lcov_error(path, line_no, "non-numeric DA: hit count")
            })?;
            record_da_count += 1;
            total_lines += 1;
            if hits > 0 {
                hit_lines += 1;
            }
        } else if line == "end_of_record" {
            if !in_record {
                return Err(lcov_error(
                    path,
                    line_no,
                    "end_of_record without matching SF:",
                ));
            }
            if record_da_count == 0 {
                return Err(lcov_error(
                    path,
                    line_no,
                    "record closed without any DA: line entries",
                ));
            }
            in_record = false;
            record_count += 1;
        } else if line.starts_with("TN:") {
            // Test name header is permitted before or within records.
        } else if in_record
            && (line.starts_with("FN:")
                || line.starts_with("FNDA:")
                || line.starts_with("FNF:")
                || line.starts_with("FNH:")
                || line.starts_with("BRDA:")
                || line.starts_with("BRF:")
                || line.starts_with("BRH:")
                || line.starts_with("LF:")
                || line.starts_with("LH:"))
        {
            // Standard auxiliary lcov fields inside an open record.
        } else {
            return Err(lcov_error(
                path,
                line_no,
                &format!("unrecognized lcov record '{line}'"),
            ));
        }
    }

    if in_record {
        return Err(DoxiteError::CoverageExtraction {
            path: path.to_path_buf(),
            reason: "unclosed lcov record missing end_of_record".to_string(),
        });
    }
    if record_count == 0 || total_lines == 0 {
        return Err(DoxiteError::CoverageExtraction {
            path: path.to_path_buf(),
            reason: "empty lcov report with zero instrumented lines"
                .to_string(),
        });
    }
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    let percent =
        ((hit_lines as f64 / total_lines as f64) * 100.0).floor() as u8;
    Ok(percent)
}

/// Extracts coverage percentage for a configured coverage species.
///
/// Returns `Ok(None)` if the species is not a coverage species or has no
/// `report` configured.
///
/// # Errors
///
/// Returns [`DoxiteError::CoverageExtraction`] if the configured coverage
/// report file is missing, unreadable, or invalid.
pub fn extract_species_coverage(
    artifacts_dir: &Path,
    species: &SpeciesSpec,
) -> DoxiteResult<Option<u8>> {
    if species.role != SpeciesRole::Coverage {
        return Ok(None);
    }
    let (Some(report), Some(format)) =
        (&species.report, species.report_format)
    else {
        return Ok(None);
    };
    let report_path = artifacts_dir.join(&species.source).join(report);
    let value = match format {
        CoverageReportFormat::CoberturaXml => {
            extract_cobertura_coverage(&report_path)?
        },
        CoverageReportFormat::Lcov => extract_lcov_coverage(&report_path)?,
    };
    Ok(Some(value))
}

fn lcov_error(path: &Path, line_no: usize, detail: &str) -> DoxiteError {
    DoxiteError::CoverageExtraction {
        path: path.to_path_buf(),
        reason: format!("line {line_no}: {detail}"),
    }
}
