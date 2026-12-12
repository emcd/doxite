//! Embedded and layered Jinja2 template loading and rendering.

use std::{collections::BTreeMap, fs};

use include_dir::{Dir, include_dir};
use indexmap::IndexMap;
use minijinja::{AutoEscape, Environment, Output, State, Value, context};
use serde::Serialize;

use crate::{
    error::{DoxiteError, DoxiteResult},
    locations::{TemplateLayers, probe_template_file},
};

/// Embedded default templates compiled from top-level `data/templates/`.
static EMBEDDED_TEMPLATES: Dir<'_> =
    include_dir!("$CARGO_MANIFEST_DIR/data/templates");

/// Filename of the main releases index template.
pub const WEBSITE_TEMPLATE_NAME: &str = "website.html.jinja";

/// Filename of the coverage badge SVG template.
pub const COVERAGE_TEMPLATE_NAME: &str = "coverage.svg.jinja";

/// One relative link entry rendered for a version's documentation or coverage.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SpeciesLink {
    /// Relative path beneath the version or alias directory (`<id>/<entry>`).
    pub path: String,
    /// Human-readable link text.
    pub label: String,
}

/// Complete context passed to `website.html.jinja`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct WebsiteRenderContext {
    /// Descending map of version label to available species identifiers.
    pub versions: IndexMap<String, Vec<String>>,
    /// Newest-overall version (first key in `versions`), if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_version: Option<String>,
    /// Map of canonical track alias to selected version label.
    pub track_versions: IndexMap<String, String>,
    /// Legacy `stable (current)` / `development (current)` map.
    pub stable_dev_versions: IndexMap<String, Vec<String>>,
    /// Selected `stable` version label, when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stable_version: Option<String>,
    /// Selected `development` version label, when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub development_version: Option<String>,
    /// Documentation links per version label.
    pub documentation_links: BTreeMap<String, Vec<SpeciesLink>>,
    /// Coverage HTML links per version label (omits report-only entries).
    pub coverage_links: BTreeMap<String, Vec<SpeciesLink>>,
}

/// Configured MiniJinja engine with resolved layered + embedded templates.
#[derive(Debug)]
pub struct TemplateEngine {
    environment: Environment<'static>,
}

impl TemplateEngine {
    /// Loads templates from `layers` with compile-time embedded fallbacks.
    ///
    /// Enables HTML/XML auto-escaping for all templates (both `.html.jinja`
    /// and `.svg.jinja`) and registers `minijinja-contrib`'s Python-compatible
    /// method callback (supporting `.items()` in templates).
    ///
    /// # Errors
    ///
    /// Returns [`DoxiteError::TemplateDiscovery`] if any override file is a
    /// broken symlink, non-regular, or unreadable, or
    /// [`DoxiteError::TemplateRender`] if any template fails syntax
    /// compilation.
    pub fn load(layers: &TemplateLayers) -> DoxiteResult<Self> {
        let mut environment = Environment::new();
        environment
            .set_auto_escape_callback(|_| AutoEscape::Custom("jinja2_html"));
        environment.set_formatter(jinja2_html_formatter);
        environment.set_unknown_method_callback(
            minijinja_contrib::pycompat::unknown_method_callback,
        );

        for name in [WEBSITE_TEMPLATE_NAME, COVERAGE_TEMPLATE_NAME] {
            let source = resolve_template_source(layers, name)?;
            environment
                .add_template_owned(name.to_string(), source)
                .map_err(|error| DoxiteError::TemplateRender {
                    template: name.to_string(),
                    source: error,
                })?;
        }

        Ok(Self { environment })
    }

    /// Renders `index.html` using `website.html.jinja`.
    ///
    /// # Errors
    ///
    /// Returns [`DoxiteError::TemplateRender`] wrapping the MiniJinja error
    /// and naming `website.html.jinja`.
    pub fn render_index(
        &self,
        data: &WebsiteRenderContext,
    ) -> DoxiteResult<String> {
        let template = self
            .environment
            .get_template(WEBSITE_TEMPLATE_NAME)
            .map_err(|error| DoxiteError::TemplateRender {
                template: WEBSITE_TEMPLATE_NAME.to_string(),
                source: error,
            })?;
        template
            .render(data)
            .map_err(|error| DoxiteError::TemplateRender {
                template: WEBSITE_TEMPLATE_NAME.to_string(),
                source: error,
            })
    }

    /// Renders a color-coded coverage badge SVG using `coverage.svg.jinja`.
    ///
    /// Color thresholds match legacy `emcdproj`: `red` (`< 50%`), `yellow`
    /// (`50..=79%`), and `green` (`>= 80%`).
    ///
    /// # Errors
    ///
    /// Returns [`DoxiteError::TemplateRender`] wrapping the MiniJinja error
    /// and naming `coverage.svg.jinja`.
    pub fn render_coverage_badge(&self, coverage: u8) -> DoxiteResult<String> {
        let color = coverage_badge_color(coverage);
        let label_text = "coverage";
        let value_text = format!("{coverage}%");
        let label_width = label_text.len() * 6 + 10;
        let value_width = value_text.len() * 6 + 15;
        let total_width = label_width + value_width;

        let template = self
            .environment
            .get_template(COVERAGE_TEMPLATE_NAME)
            .map_err(|error| DoxiteError::TemplateRender {
            template: COVERAGE_TEMPLATE_NAME.to_string(),
            source: error,
        })?;
        template
            .render(context! {
                color => color,
                total_width => total_width,
                label_text => label_text,
                value_text => value_text,
                label_width => label_width,
                value_width => value_width,
            })
            .map_err(|error| DoxiteError::TemplateRender {
                template: COVERAGE_TEMPLATE_NAME.to_string(),
                source: error,
            })
    }
}

/// Returns the coverage badge fill color for an integer percentage (`0..=100`).
#[must_use]
pub fn coverage_badge_color(coverage: u8) -> &'static str {
    if coverage < 50 {
        "red"
    } else if coverage < 80 {
        "yellow"
    } else {
        "green"
    }
}

/// Escapes HTML/SVG text matching Python Jinja2 / MarkupSafe semantics
/// (`&`, `<`, `>`, `"`, `'`) while preserving `/` unescaped in URLs.
fn jinja2_html_formatter(
    out: &mut Output,
    state: &State<'_, '_>,
    value: &Value,
) -> Result<(), minijinja::Error> {
    if value.is_safe() || matches!(state.auto_escape(), AutoEscape::None) {
        write!(out, "{value}")?;
        return Ok(());
    }
    let rendered = value.to_string();
    for ch in rendered.chars() {
        match ch {
            '&' => out.write_str("&amp;")?,
            '<' => out.write_str("&lt;")?,
            '>' => out.write_str("&gt;")?,
            '"' => out.write_str("&#34;")?,
            '\'' => out.write_str("&#39;")?,
            other => write!(out, "{other}")?,
        }
    }
    Ok(())
}

fn resolve_template_source(
    layers: &TemplateLayers,
    template_name: &str,
) -> DoxiteResult<String> {
    let dirs: Vec<&std::path::Path> = match layers {
        TemplateLayers::Explicit(dir) => vec![dir.as_path()],
        TemplateLayers::Layered(dirs) => {
            dirs.iter().map(std::path::PathBuf::as_path).collect()
        },
    };
    for dir in dirs {
        if let Some(found) = probe_template_file(dir, template_name)? {
            return fs::read_to_string(&found).map_err(|error| {
                DoxiteError::TemplateDiscovery {
                    path: found,
                    reason: format!("cannot read template file: {error}"),
                }
            });
        }
    }
    let embedded =
        EMBEDDED_TEMPLATES.get_file(template_name).ok_or_else(|| {
            DoxiteError::TemplateDiscovery {
                path: std::path::PathBuf::from(template_name),
                reason: "embedded default template missing".to_string(),
            }
        })?;
    embedded.contents_utf8().map(str::to_string).ok_or_else(|| {
        DoxiteError::TemplateDiscovery {
            path: std::path::PathBuf::from(template_name),
            reason: "embedded default template is not valid UTF-8".to_string(),
        }
    })
}
