use std::{path::PathBuf, process};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use rust_edm::core::{
    PartKind, Vault, VaultConfig,
    demo::create_telescope_demo,
    solidcraft::generate_previews,
    workspace::{checkin, checkout, save_baseline, status},
};

#[derive(Parser)]
#[command(name = "edm", about = "File-based SolidCraft engineering data manager")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Init {
        vault: PathBuf,
        #[arg(long, default_value = "EDM Vault")]
        name: String,
        #[arg(long, default_value = "TEL")]
        prefix: String,
    },
    New {
        vault: PathBuf,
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
        vault: PathBuf,
        number: String,
        files: Vec<PathBuf>,
    },
    Revise {
        vault: PathBuf,
        number: String,
        #[arg(long, default_value = "")]
        comment: String,
    },
    Release {
        vault: PathBuf,
        number: String,
        revision: String,
    },
    List {
        vault: PathBuf,
    },
    Show {
        vault: PathBuf,
        number: String,
    },
    Checkout {
        vault: PathBuf,
        number: String,
        workspace: PathBuf,
        #[arg(long, default_value = "latest")]
        config: String,
    },
    Checkin {
        vault: PathBuf,
        workspace: PathBuf,
    },
    Status {
        workspace: PathBuf,
    },
    Baseline {
        vault: PathBuf,
        name: String,
        workspace: PathBuf,
    },
    Preview {
        vault: PathBuf,
        number: String,
        #[arg(long)]
        revision: Option<String>,
    },
    Demo {
        vault: PathBuf,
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
            vault,
            name,
            prefix,
        } => {
            let config = VaultConfig {
                name,
                number_prefix: prefix,
                ..VaultConfig::default()
            };
            Vault::initialize(&vault, config)?;
            println!("Initialized vault at {}", vault.display());
        }
        Command::New {
            vault,
            name,
            kind,
            stem,
            description,
            files,
        } => {
            let vault = Vault::open(vault)?;
            let kind = match kind {
                Kind::Part => PartKind::Part,
                Kind::Assembly => PartKind::Assembly,
            };
            let part = vault.create_part(&name, kind, &stem, &description, &files)?;
            println!("Created {} {} at revision A.1", part.number, part.name);
        }
        Command::Add {
            vault,
            number,
            files,
        } => {
            let revision = Vault::open(vault)?.add_files(&number, &files)?;
            println!("Updated {} {}", number, revision.id);
        }
        Command::Revise {
            vault,
            number,
            comment,
        } => {
            let revision = Vault::open(vault)?.revise(&number, &comment)?;
            println!("Started {} {}", number, revision.id);
        }
        Command::Release {
            vault,
            number,
            revision,
        } => {
            let revision = Vault::open(vault)?.release(&number, &revision)?;
            println!("Released {} {}", number, revision.id);
        }
        Command::List { vault } => {
            let vault = Vault::open(vault)?;
            for part in vault.list_parts()? {
                let revision = vault.latest_revision(&part.number)?;
                println!(
                    "{}  {}  {} {}",
                    part.number,
                    part.name,
                    revision.id,
                    format!("{:?}", revision.state)
                );
            }
        }
        Command::Show { vault, number } => {
            let vault = Vault::open(vault)?;
            let part = vault.part(&number)?;
            println!(
                "{} — {} ({:?})\n{}",
                part.number, part.name, part.kind, part.description
            );
            for revision in vault.revisions(&number)? {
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
            vault,
            number,
            workspace,
            config,
        } => {
            let manifest = checkout(&Vault::open(vault)?, &number, &workspace, &config)?;
            println!(
                "Checked out {} part(s) into {}",
                manifest.entries.len(),
                workspace.display()
            );
        }
        Command::Checkin { vault, workspace } => {
            let revisions = checkin(&Vault::open(vault)?, &workspace)?;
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
            vault,
            name,
            workspace,
        } => {
            let baseline = save_baseline(&Vault::open(vault)?, &name, workspace)?;
            println!(
                "Saved baseline {} with {} part(s)",
                baseline.name,
                baseline.parts.len()
            );
        }
        Command::Preview {
            vault,
            number,
            revision,
        } => {
            let vault = Vault::open(vault)?;
            let revision = match revision {
                Some(revision) => vault.revision(&number, &revision)?,
                None => vault.latest_revision(&number)?,
            };
            let dir = vault.revision_dir(&number, &revision.id);
            let model = revision
                .files
                .iter()
                .find(|f| f.name.ends_with(".sc"))
                .context("revision has no .sc model")?;
            generate_previews(&vault.config.solidcraft_cli, dir.join(&model.name), &dir)?;
            println!("Generated previews in {}", dir.display());
        }
        Command::Demo { vault } => {
            let parts = create_telescope_demo(&Vault::open(vault)?)?;
            println!("Created telescope demo with {} parts:", parts.len());
            for part in parts {
                println!("  {}  {}", part.number, part.name);
            }
        }
    }
    Ok(())
}
