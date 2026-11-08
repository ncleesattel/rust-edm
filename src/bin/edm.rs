use std::{path::PathBuf, process};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use rust_edm::core::{
    PartKind, Project, ProjectConfig,
    demo::create_telescope_demo,
    solidcraft::generate_previews,
    workspace::{checkin, checkout, save_baseline, status},
};

#[derive(Parser)]
#[command(
    name = "edm",
    about = "File-based SolidCraft engineering data manager (projects are plain folders)"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create a new project in a new or empty folder
    #[command(visible_alias = "create")]
    Init {
        project: PathBuf,
        #[arg(long, default_value = "EDM Project")]
        name: String,
        #[arg(long, default_value = "TEL")]
        prefix: String,
        #[arg(long, default_value_t = 4)]
        digits: usize,
        #[arg(long, default_value = "solidcraft-cli")]
        solidcraft: String,
    },
    New {
        project: PathBuf,
        name: String,
        #[arg(long, value_enum, default_value_t = Kind::Part)]
        kind: Kind,
        #[arg(long)]
        stem: String,
        #[arg(long, default_value = "")]
        description: String,
        #[arg(long, num_args = 0..)]
        files: Vec<PathBuf>,
    },
    Add {
        project: PathBuf,
        number: String,
        files: Vec<PathBuf>,
    },
    Revise {
        project: PathBuf,
        number: String,
        #[arg(long, default_value = "")]
        comment: String,
    },
    Release {
        project: PathBuf,
        number: String,
        revision: String,
    },
    List {
        project: PathBuf,
    },
    Show {
        project: PathBuf,
        number: String,
    },
    Checkout {
        project: PathBuf,
        number: String,
        workspace: PathBuf,
        #[arg(long, default_value = "latest")]
        config: String,
    },
    Checkin {
        project: PathBuf,
        workspace: PathBuf,
    },
    Status {
        workspace: PathBuf,
    },
    Baseline {
        project: PathBuf,
        name: String,
        workspace: PathBuf,
    },
    Preview {
        project: PathBuf,
        number: String,
        #[arg(long)]
        revision: Option<String>,
    },
    Demo {
        project: PathBuf,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Kind {
    Part,
    Assembly,
}

fn main() {
    if let Err(error) = run() {
        eprintln!("error: {error:#}");
        process::exit(1);
    }
}

fn run() -> Result<()> {
    match Cli::parse().command {
        Command::Init {
            project,
            name,
            prefix,
            digits,
            solidcraft,
        } => {
            let config = ProjectConfig {
                name,
                number_prefix: prefix,
                number_digits: digits,
                solidcraft_cli: solidcraft,
            };
            Project::initialize(&project, config)?;
            println!("Initialized project at {}", project.display());
        }
        Command::New {
            project,
            name,
            kind,
            stem,
            description,
            files,
        } => {
            let project = Project::open(project)?;
            let kind = match kind {
                Kind::Part => PartKind::Part,
                Kind::Assembly => PartKind::Assembly,
            };
            let part = project.create_part(&name, kind, &stem, &description, &files)?;
            println!("Created {} {} at revision A.1", part.number, part.name);
        }
        Command::Add {
            project,
            number,
            files,
        } => {
            let revision = Project::open(project)?.add_files(&number, &files)?;
            println!("Updated {} {}", number, revision.id);
        }
        Command::Revise {
            project,
            number,
            comment,
        } => {
            let revision = Project::open(project)?.revise(&number, &comment)?;
            println!("Started {} {}", number, revision.id);
        }
        Command::Release {
            project,
            number,
            revision,
        } => {
            let revision = Project::open(project)?.release(&number, &revision)?;
            println!("Released {} {}", number, revision.id);
        }
        Command::List { project } => {
            let project = Project::open(project)?;
            for part in project.list_parts()? {
                let revision = project.latest_revision(&part.number)?;
                println!(
                    "{}  {}  {} {}",
                    part.number,
                    part.name,
                    revision.id,
                    format!("{:?}", revision.state)
                );
            }
        }
        Command::Show { project, number } => {
            let project = Project::open(project)?;
            let part = project.part(&number)?;
            println!(
                "{} — {} ({:?})\n{}",
                part.number, part.name, part.kind, part.description
            );
            for revision in project.revisions(&number)? {
                println!(
                    "  {} {:?}  {} file(s)  {}",
                    revision.id,
                    revision.state,
                    revision.files.len(),
                    revision.comment
                );
                for child in revision.bom {
                    println!("    {} × {}", child.number, child.qty);
                }
            }
        }
        Command::Checkout {
            project,
            number,
            workspace,
            config,
        } => {
            let manifest = checkout(&Project::open(project)?, &number, &workspace, &config)?;
            println!(
                "Checked out {} part(s) into {}",
                manifest.entries.len(),
                workspace.display()
            );
        }
        Command::Checkin { project, workspace } => {
            let revisions = checkin(&Project::open(project)?, &workspace)?;
            for revision in revisions {
                println!("Checked in {}", revision.id);
            }
        }
        Command::Status { workspace } => {
            let mut dirty = false;
            for (file, changed) in status(&workspace)? {
                println!("{} {}", if changed { "modified" } else { "clean" }, file);
                dirty |= changed;
            }
            if !dirty {
                println!("Workspace is clean");
            }
        }
        Command::Baseline {
            project,
            name,
            workspace,
        } => {
            let baseline = save_baseline(&Project::open(project)?, &name, workspace)?;
            println!(
                "Saved baseline {} with {} part(s)",
                baseline.name,
                baseline.parts.len()
            );
        }
        Command::Preview {
            project,
            number,
            revision,
        } => {
            let project = Project::open(project)?;
            let revision = match revision {
                Some(revision) => project.revision(&number, &revision)?,
                None => project.latest_revision(&number)?,
            };
            let dir = project.revision_dir(&number, &revision.id);
            let model = revision
                .files
                .iter()
                .find(|f| f.name.ends_with(".sc"))
                .context("revision has no .sc model")?;
            generate_previews(&project.config.solidcraft_cli, dir.join(&model.name), &dir)?;
            println!("Generated previews in {}", dir.display());
        }
        Command::Demo { project } => {
            let parts = create_telescope_demo(&Project::open(project)?)?;
            println!("Created telescope demo with {} parts:", parts.len());
            for part in parts {
                println!("  {}  {}", part.number, part.name);
            }
        }
    }
    Ok(())
}
