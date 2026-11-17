use std::{path::PathBuf, process};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use rust_edm::core::{
    ParentUpdate, PartKind, Project, ProjectConfig,
    demo::create_telescope_demo,
    external,
    history::local_time,
    release,
    solidcraft::{detect_app, generate_previews, open_in_app, resolve_app},
    step_import::{ImportOptions, import_step, read_structure, selected_structure},
    workspace::{
        add_to_workspace, checkin_report, checkout, default_view_dir, delete_part, new_assembly,
        open_read_only_view, read_manifest, release_configurations, remove_from_workspace,
        save_baseline, select_revision, status,
    },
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
        /// SolidCraft desktop application; found through its .desktop entry when omitted
        #[arg(long)]
        solidcraft_app: Option<String>,
        /// Name recorded in the history and on release forms (default: your login name)
        #[arg(long, default_value = "")]
        user: String,
        /// GPG key (fingerprint) that signs release manifests; unsigned when omitted
        #[arg(long, default_value = "")]
        gpg_key: String,
    },
    /// Show or change project settings; an empty value clears a setting
    Settings {
        project: PathBuf,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        user: Option<String>,
        #[arg(long)]
        gpg_key: Option<String>,
    },
    /// List the GPG secret keys that can sign release manifests
    GpgKeys,
    /// Show the history log of a part
    History {
        project: PathBuf,
        number: String,
    },
    /// Write (or rewrite) the release form, manifest and signature of a released revision
    ReleaseForm {
        project: PathBuf,
        number: String,
        revision: String,
    },
    /// Check a released revision's tree against its release manifest and signature
    Verify {
        project: PathBuf,
        number: String,
        revision: String,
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
    /// Bring back an older revision as a new one, e.g. C.1 after E becomes F.1
    RollBack {
        project: PathBuf,
        number: String,
        /// The revision to bring back, e.g. C.1
        revision: String,
        #[arg(long, default_value = "")]
        comment: String,
        /// Release the new revision straight away (with any unreleased parts below it)
        #[arg(long)]
        release: bool,
    },
    /// Release a revision; assemblies need all their parts released first
    Release {
        project: PathBuf,
        number: String,
        revision: String,
        /// Also release every unreleased part and sub-assembly below it
        #[arg(long)]
        with_children: bool,
    },
    /// List the parts with the revision a configuration uses
    List {
        project: PathBuf,
        /// latest, released, baseline:<name> or release:<top number>:<revision>, e.g. release:TEL-0008:A
        #[arg(long, default_value = "latest")]
        config: String,
    },
    /// List the releases of the top-level assemblies, usable as --config release:<number>:<revision>
    Releases {
        project: PathBuf,
    },
    /// Use a released part or assembly of another project here (its released tree is copied in)
    UseFrom {
        project: PathBuf,
        /// The other project's folder
        source: PathBuf,
        number: String,
        /// The release to use, e.g. B or B.1; the latest release when omitted
        #[arg(long)]
        revision: Option<String>,
    },
    /// Use another release of a part from another project; assemblies here follow it
    UseRelease {
        project: PathBuf,
        number: String,
        revision: String,
    },
    /// List the releases of a part from another project, and which one is in use
    ExternalReleases {
        project: PathBuf,
        number: String,
    },
    /// Let copies of parts from other projects follow the release states there (e.g. obsolete)
    Sync {
        project: PathBuf,
    },
    /// Show every assembly using a part, at all levels, in this and other known projects
    WhereUsed {
        project: PathBuf,
        number: String,
        /// More project folders to search (projects opened in the app are searched anyway)
        #[arg(long = "also")]
        also: Vec<PathBuf>,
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
    /// Add a part and its children to a workspace (created if needed) and lock them
    AddToWorkspace {
        project: PathBuf,
        number: String,
        workspace: PathBuf,
        #[arg(long, default_value = "latest")]
        config: String,
    },
    /// Remove a part from a workspace (its files and lock); the part stays in the project
    RemoveFromWorkspace {
        project: PathBuf,
        number: String,
        workspace: PathBuf,
        /// Throw away changes that were not checked in
        #[arg(long)]
        discard: bool,
    },
    /// Delete a part or assembly; its folder is moved to <project>/deleted
    Delete {
        project: PathBuf,
        number: String,
        /// Also remove the part from this workspace
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Throw away workspace changes that were not checked in
        #[arg(long)]
        discard: bool,
    },
    /// Create an assembly from parts, e.g. --part TEL-0001 --part TEL-0006:4
    NewAssembly {
        project: PathBuf,
        name: String,
        workspace: PathBuf,
        #[arg(long, default_value = "")]
        description: String,
        #[arg(long = "part")]
        parts: Vec<String>,
        /// Open the new assembly in SolidCraft
        #[arg(long)]
        open: bool,
    },
    /// Import a STEP assembly: its parts become parts and its assemblies assemblies of them
    ImportStep {
        project: PathBuf,
        step: PathBuf,
        /// Keep products that are identical copies (Name, Name_1, ...) as separate parts
        #[arg(long)]
        no_merge: bool,
        /// Only show the structure that would be imported
        #[arg(long)]
        dry_run: bool,
        /// Import only this sub-assembly (or part), by its name in the STEP file
        #[arg(long)]
        subassembly: Option<String>,
    },
    /// Open a part in SolidCraft: the workspace copy when checked out, otherwise a read-only view
    Open {
        project: PathBuf,
        number: String,
        #[arg(long, default_value = "latest")]
        config: String,
        /// Only print the file that would be opened
        #[arg(long)]
        print: bool,
    },
    /// Check in all changed and new files of a workspace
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
    /// Reload the linked parts of in-work assembly revisions and make their previews again
    Refresh {
        project: PathBuf,
        /// Assemblies to refresh (with the assemblies below them); all when none are given
        numbers: Vec<String>,
    },
    Demo {
        project: PathBuf,
    },
}

fn print_release_record(record: &std::result::Result<release::ReleaseRecord, String>) {
    match record {
        Ok(record) => {
            println!("Release form: {}", record.form.display());
            println!("Manifest:     {}", record.manifest.display());
            println!("Signature:    {}", record.signing.describe());
        }
        Err(error) => eprintln!("warning: no release form was written: {error}"),
    }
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
            solidcraft_app,
            user,
            gpg_key,
        } => {
            let config = ProjectConfig {
                name,
                number_prefix: prefix,
                number_digits: digits,
                solidcraft_cli: solidcraft,
                solidcraft_app: solidcraft_app.or_else(detect_app).unwrap_or_default(),
                user,
                gpg_key,
            };
            Project::initialize(&project, config)?;
            println!("Initialized project at {}", project.display());
        }
        Command::Settings {
            project,
            name,
            user,
            gpg_key,
        } => {
            let mut project = Project::open(project)?;
            let mut config = project.config.clone();
            let changed = name.is_some() || user.is_some() || gpg_key.is_some();
            if let Some(name) = name {
                config.name = name;
            }
            if let Some(user) = user {
                config.user = user.trim().to_owned();
            }
            if let Some(key) = gpg_key {
                config.gpg_key = key.trim().to_owned();
            }
            if changed {
                project.save_config(config)?;
            }
            let config = &project.config;
            println!("name      {}", config.name);
            println!("prefix    {} ({} digits)", config.number_prefix, config.number_digits);
            println!("user      {} (recorded as {})", config.user, project.user());
            println!(
                "gpg_key   {}",
                if config.gpg_key.is_empty() { "(none: releases are unsigned)" } else { &config.gpg_key }
            );
        }
        Command::GpgKeys => {
            let keys = release::secret_keys()?;
            if keys.is_empty() {
                println!("No GPG secret keys found (create one with: gpg --full-generate-key)");
            }
            for (fingerprint, uid) in keys {
                println!("{fingerprint}  {uid}");
            }
        }
        Command::History { project, number } => {
            let project = Project::open(project)?;
            for event in project.history(&number)? {
                let workspace = if event.workspace.is_empty() {
                    String::new()
                } else {
                    format!("  [{}]", event.workspace)
                };
                println!(
                    "{}  {:<12} {:<14} {:<5} {}{workspace}",
                    local_time(&event.time),
                    event.user,
                    event.action.label(),
                    event.revision,
                    event.comment
                );
            }
        }
        Command::ReleaseForm {
            project,
            number,
            revision,
        } => {
            let project = Project::open(project)?;
            let record = release::write_release_record(&project, &number, &revision)?;
            print_release_record(&Ok(record));
        }
        Command::Verify {
            project,
            number,
            revision,
        } => {
            let report = release::verify_release(&Project::open(project)?, &number, &revision)?;
            for problem in &report.problems {
                println!("  problem: {problem}");
            }
            println!("{}", report.summary());
            if !report.ok() {
                process::exit(2);
            }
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
        Command::ImportStep {
            project,
            step,
            no_merge,
            dry_run,
            subassembly,
        } => {
            let mut options = ImportOptions {
                merge_identical: !no_merge,
                root: None,
            };
            let mut structure = read_structure(&step, &options)?;
            if let Some(name) = &subassembly {
                let root = structure
                    .find(name)
                    .with_context(|| format!("no product called {name} in {}", step.display()))?;
                options.root = Some(root);
                structure = selected_structure(&structure, &options)?;
            }
            for (level, node, qty) in structure.outline() {
                let node = &structure.nodes[node];
                let kind = if node.is_assembly() { "assembly" } else { "part" };
                println!("{}{} ×{qty} ({kind})", "  ".repeat(level), node.name);
            }
            for warning in &structure.warnings {
                eprintln!("warning: {warning}");
            }
            println!(
                "{} part(s) and {} assembly(ies)",
                structure.part_count(),
                structure.assembly_count()
            );
            if !dry_run {
                let project = Project::open(project)?;
                let report = import_step(&project, &step, &options, |index, count, name| {
                    println!("[{}/{count}] {name}", index + 1);
                })?;
                for part in &report.created {
                    println!("Created {} {}", part.number, part.name);
                }
                println!("Top level: {}", report.top.join(", "));
            }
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
            let (revision, parents) = Project::open(project)?.revise_with_parents(&number, &comment)?;
            println!("Started {} {}", number, revision.id);
            print_parent_updates(&parents);
        }
        Command::RollBack {
            project,
            number,
            revision,
            comment,
            release,
        } => {
            let project = Project::open(project)?;
            let (new, parents) = project.roll_back_with_parents(&number, &revision, &comment)?;
            println!("Rolled back {number} to {revision} as {}", new.id);
            print_parent_updates(&parents);
            if release {
                let outcome = project.release_tree(&number, &new.id, true)?;
                for (number, revision) in &outcome.released {
                    println!("Released {} {}", number, revision.id);
                }
                print_release_record(&outcome.record);
            }
        }
        Command::Release {
            project,
            number,
            revision,
            with_children,
        } => {
            let project = Project::open(project)?;
            if with_children {
                let outcome = project.release_tree(&number, &revision, true)?;
                for (number, revision) in &outcome.released {
                    println!("Released {} {}", number, revision.id);
                }
                print_release_record(&outcome.record);
            } else {
                let unreleased = project.unreleased_children(&number, &revision)?;
                if !unreleased.is_empty() {
                    eprintln!("{number} {revision} uses parts that are not released:");
                    for item in &unreleased {
                        eprintln!("  {} {} {} ({:?})", item.number, item.revision, item.name, item.state);
                    }
                    anyhow::bail!("release them first, or use --with-children to release them all");
                }
                let outcome = project.release_tree(&number, &revision, false)?;
                println!("Released {} {}", number, revision);
                print_release_record(&outcome.record);
            }
        }
        Command::List { project, config } => {
            let project = Project::open(project)?;
            for part in project.list_parts()? {
                let Ok(revision) = select_revision(&project, &part.number, &config) else {
                    println!("{}  {}  -", part.number, part.name);
                    continue;
                };
                let from = part
                    .origin
                    .as_ref()
                    .map(|origin| format!("  (from {})", origin.project_name))
                    .unwrap_or_default();
                println!(
                    "{}  {}  {} {:?}{from}",
                    part.number, part.name, revision.id, revision.state
                );
            }
        }
        Command::UseFrom {
            project,
            source,
            number,
            revision,
        } => {
            let project = Project::open(project)?;
            let outcome = external::import_from_project(&project, &source, &number, revision.as_deref())?;
            external::remember_project(project.root());
            external::remember_project(&source);
            print_use_outcome(&outcome);
        }
        Command::UseRelease {
            project,
            number,
            revision,
        } => {
            let project = Project::open(project)?;
            print_use_outcome(&external::use_release(&project, &number, &revision)?);
        }
        Command::ExternalReleases { project, number } => {
            let project = Project::open(project)?;
            if let Some(origin) = project.origin(&number) {
                println!("{number} comes from {} ({})", origin.project_name, origin.project);
            }
            for release in external::available_releases(&project, &number)? {
                println!(
                    "{} {}  {:?}{}{}  {}",
                    if release.in_use { "*" } else { " " },
                    release.revision,
                    release.state,
                    if release.copied { "" } else { "  (not copied yet)" },
                    if release.in_use { "  in use" } else { "" },
                    release.comment
                );
            }
        }
        Command::Sync { project } => {
            let project = Project::open(project)?;
            let (changes, unreachable) = external::sync_states(&project)?;
            for (number, revision, state) in &changes {
                println!("{number} {revision} is now {state:?}");
            }
            for source in &unreachable {
                eprintln!("warning: project {source} could not be opened");
            }
            for (number, in_use, newest) in external::newer_releases(&project)? {
                println!("{number}: uses {in_use}, release {newest} is available (edm use-release)");
            }
            if changes.is_empty() {
                println!("Release states are up to date");
            }
        }
        Command::WhereUsed {
            project,
            number,
            also,
        } => {
            let project = Project::open(project)?;
            let mut others = external::known_projects();
            others.extend(also);
            let lines = external::where_used_report(&project, &number, &others)?;
            if lines.is_empty() {
                println!("{number} is not used by any assembly");
            }
            for line in lines {
                let indent = "  ".repeat(line.level);
                if line.copy {
                    let note = if line.revisions.is_empty() {
                        "original".to_owned()
                    } else {
                        format!("copy, uses {}", line.revisions.join(", "))
                    };
                    println!("{indent}[{}] {} {} ({note})", line.project_name, line.number, line.name);
                } else {
                    println!(
                        "{indent}{} {}  in {}{}",
                        line.number,
                        line.name,
                        line.revisions.join(", "),
                        if line.latest { "" } else { "  (not in the latest revision)" }
                    );
                }
            }
        }
        Command::Releases { project } => {
            let project = Project::open(project)?;
            let releases = release_configurations(&project)?;
            if releases.is_empty() {
                println!("No top-level assembly has been released yet");
            }
            for release in releases {
                println!("{}  {}", release.key(), release.label());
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
                for child in project.effective_bom(&number, &revision)? {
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
        Command::AddToWorkspace {
            project,
            number,
            workspace,
            config,
        } => {
            let manifest = add_to_workspace(&Project::open(project)?, &number, &workspace, &config)?;
            println!(
                "Workspace {} now holds {} part(s)",
                workspace.display(),
                manifest.entries.len()
            );
        }
        Command::RemoveFromWorkspace {
            project,
            number,
            workspace,
            discard,
        } => {
            remove_from_workspace(&Project::open(project)?, &number, &workspace, discard)?;
            println!("Removed {number} from {}", workspace.display());
        }
        Command::Delete {
            project,
            number,
            workspace,
            discard,
        } => {
            let moved = delete_part(&Project::open(project)?, &number, workspace.as_deref(), discard)?;
            println!("Deleted {number}; its files were moved to {}", moved.display());
        }
        Command::NewAssembly {
            project,
            name,
            workspace,
            description,
            parts,
            open,
        } => {
            let project = Project::open(project)?;
            let mut components = Vec::new();
            for item in parts {
                let (number, qty) = match item.split_once(':') {
                    Some((number, qty)) => (
                        number.to_owned(),
                        qty.parse().with_context(|| format!("invalid quantity in {item}"))?,
                    ),
                    None => (item, 1),
                };
                components.push((number, qty));
            }
            let (part, path) = new_assembly(&project, &name, &description, &components, &workspace)?;
            println!("Created {} {} at {}", part.number, part.name, path.display());
            if open {
                open_in_app(&resolve_app(&project.config.solidcraft_app)?, &path)?;
                println!("Opened in SolidCraft");
            }
        }
        Command::Open {
            project,
            number,
            config,
            print,
        } => {
            let project = Project::open(project)?;
            let path = match project.lock_owner(&number)? {
                Some(workspace) => read_manifest(&workspace)?
                    .model_path(&workspace, &number)
                    .context("part is checked out but missing from its workspace")?,
                None => open_read_only_view(
                    &project,
                    &number,
                    &config,
                    default_view_dir(&project, &number)?,
                )?,
            };
            if print {
                println!("{}", path.display());
            } else {
                open_in_app(&resolve_app(&project.config.solidcraft_app)?, &path)?;
                println!("Opened {} in SolidCraft", path.display());
            }
        }
        Command::Checkin { project, workspace } => {
            let project = Project::open(project)?;
            let report = checkin_report(&project, &workspace)?;
            if report.revisions.is_empty() {
                println!("Nothing to check in");
            }
            for (number, revision) in &report.revisions {
                println!("Checked in {number} {}", revision.id);
            }
            print_parent_updates(&report.parents);
        }
        Command::Status { workspace } => {
            let mut dirty = false;
            for (file, changed) in status(&workspace)? {
                match file.strip_prefix("new:") {
                    Some(name) => println!("new      {name}"),
                    None => println!("{} {}", if changed { "modified" } else { "clean   " }, file),
                }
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
        Command::Refresh { project, numbers } => {
            let project = Project::open(project)?;
            let refreshed = project.refresh_assemblies(&numbers)?;
            if refreshed.is_empty() {
                println!("No in-work assembly revision to refresh");
            }
            for (number, revision, problem) in refreshed {
                println!("Refreshed {number} {revision}");
                if let Some(problem) = problem {
                    eprintln!("warning: {problem}");
                }
            }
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

fn print_use_outcome(outcome: &external::UseOutcome) {
    let (number, revision) = &outcome.top;
    println!("Using {number} {revision}");
    for (number, revision) in &outcome.copied {
        println!("  copied {number} {revision}");
    }
    for (number, from, to) in &outcome.selected {
        if !from.is_empty() {
            println!("  {number}: {from} -> {to}");
        }
    }
    print_parent_updates(&outcome.parents);
}

fn print_parent_updates(parents: &[ParentUpdate]) {
    for parent in parents {
        match (&parent.revision, &parent.problem) {
            (Some(revision), problem) => {
                println!(
                    "Updated assembly {} {}: {} -> {revision}",
                    parent.number, parent.name, parent.from
                );
                if let Some(problem) = problem {
                    eprintln!("warning: {problem}");
                }
            }
            (None, Some(problem)) => eprintln!("warning: not updated: {problem}"),
            (None, None) => {}
        }
    }
}
