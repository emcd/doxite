//! Command-line interface for `doxite`.

use std::{path::PathBuf, process::ExitCode};

use clap::{Parser, Subcommand};
use doxite::{
    DiscoveryOverrides, SurveyRequest, UpdateRequest, survey, update,
};

/// Static releases page generator for documentation and coverage reports.
#[derive(Debug, Parser)]
#[command(name = "doxite", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Surveys release versions published in the static website read-only.
    Survey {
        /// Fetches `origin/publication` read-only and inspects its archive.
        #[arg(long)]
        use_extant: bool,
        /// Explicit project root directory overriding Git discovery.
        #[arg(long, value_name = "PATH")]
        project_anchor: Option<PathBuf>,
    },
    /// Updates the static releases website for a specific release version.
    Update {
        /// Release version label to publish.
        version: String,
        /// Fetches `origin/publication` archive as the staging baseline.
        #[arg(long)]
        use_extant: bool,
        /// Pushes verified minimal commit to `origin/publication`.
        /// Implies `--use-extant` to prevent data loss.
        #[arg(long)]
        production: bool,
        /// Track and species configuration TOML file for publication.
        #[arg(long, value_name = "PATH")]
        configuration: Option<PathBuf>,
        /// Legacy-link inventory TOML file for pre-promotion validation.
        #[arg(long, value_name = "PATH")]
        legacy_inventory: Option<PathBuf>,
        /// Explicit template override directory.
        #[arg(long, value_name = "PATH")]
        templates: Option<PathBuf>,
        /// Explicit project root directory overriding Git discovery.
        #[arg(long, value_name = "PATH")]
        project_anchor: Option<PathBuf>,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Commands::Survey {
            use_extant,
            project_anchor,
        } => {
            let request = SurveyRequest {
                project_anchor,
                use_extant,
            };
            match survey(&request) {
                Ok(report) => {
                    println!("{}", report.format_display());
                    ExitCode::SUCCESS
                },
                Err(error) => {
                    eprintln!("error: {error}");
                    ExitCode::FAILURE
                },
            }
        },
        Commands::Update {
            version,
            use_extant,
            production,
            configuration,
            legacy_inventory,
            templates,
            project_anchor,
        } => {
            let request = UpdateRequest {
                version,
                project_anchor,
                use_extant,
                production,
                configuration,
                tracks_override: None,
                legacy_inventory,
                templates,
                discovery_overrides: DiscoveryOverrides::default(),
            };
            match update(&request) {
                Ok(outcome) => {
                    for warning in &outcome.warnings {
                        eprintln!("{warning}");
                    }
                    ExitCode::SUCCESS
                },
                Err(error) => {
                    eprintln!("error: {error}");
                    ExitCode::FAILURE
                },
            }
        },
    }
}
