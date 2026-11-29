use std::{path::PathBuf, process};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use crate::core::{
    DocCategory, ParentUpdate, PartKind, Project, ProjectConfig,
    OrderItem, addenda, build, docs,
    demo::create_telescope_demo,
    manufacturing,
    external, slicer,
    history::local_time,
    release,
    solidcraft::{detect_app, generate_previews, open_in_app, resolve_app},
    step_import::{ImportOptions, import_step, read_structure, selected_structure},
    workspace::{
        add_to_workspace, checkin_report, checkout, default_view_dir, delete_part, delete_tree, new_assembly,
        open_read_only_view, read_manifest, release_configurations, remove_from_workspace,
        save_baseline, select_revision, slug, status, wipe_preview, wipe_workspace,
    },
};

#[derive(Subcommand)]
enum DocCommand {
    /// List the documents of a category
    List { project: PathBuf, category: DocCategory },
    /// Copy files into a category; names that are there already are refused (use replace)
    Add {
        project: PathBuf,
        category: DocCategory,
        #[arg(required = true)]
        files: Vec<PathBuf>,
        #[arg(long, default_value = "")]
        note: String,
    },
    /// Replace a document with a new file; the old one is kept in .replaced/
    Replace {
        project: PathBuf,
        category: DocCategory,
        name: String,
        file: PathBuf,
        #[arg(long, default_value = "")]
        note: String,
    },
    /// Delete a document (moved to deleted/docs/)
    Delete { project: PathBuf, category: DocCategory, name: String },
    /// Print the folder of a category (created if missing), e.g. to open it in a file manager
    Path { project: PathBuf, category: DocCategory, name: Option<String> },
}

#[derive(Subcommand)]
enum BuildCommand {
    /// List the Build items (fixtures, protective plates, holding devices)
    List { project: PathBuf },
    /// Create a Build item from a SolidCraft file and optional documents
    New {
        project: PathBuf,
        name: String,
        #[arg(long, value_enum, default_value_t = Kind::Part)]
        kind: Kind,
        #[arg(long, default_value = "")]
        description: String,
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
    /// Import a STEP file into the Build area
    Import {
        project: PathBuf,
        step: PathBuf,
        #[arg(long)]
        no_merge: bool,
        /// Keep a part with several solid bodies as one part (default: one part per body)
        #[arg(long)]
        no_split: bool,
        /// Import only this product (sub-assembly or part) and what is below it
        #[arg(long)]
        subassembly: Option<String>,
    },
    /// Add files to a Build item or replace files of the same name (a .sc replaces its model)
    Add {
        project: PathBuf,
        number: String,
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
    /// Remove a file from a Build item
    Remove { project: PathBuf, number: String, file: String },
    /// Delete a Build item (moved to build/deleted/)
    Delete {
        project: PathBuf,
        number: String,
        /// Also delete the parts the assembly contains (parts used elsewhere stay)
        #[arg(long)]
        with_contents: bool,
    },
    /// Make the 3MF and ISO PNG previews of a Build item again
    Previews { project: PathBuf, number: String },
}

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
        /// PrusaSlicer program (command line); empty means flatpak run com.prusa3d.PrusaSlicer
        #[arg(long)]
        prusaslicer: Option<String>,
        /// SolidCraft desktop application (command line); empty finds it through its .desktop entry
        #[arg(long)]
        solidcraft_app: Option<String>,
        /// SolidCraft command line tool; empty means solidcraft-cli
        #[arg(long)]
        solidcraft_cli: Option<String>,
        /// FreeCAD command line tool (FreeCADCmd) for the 3MF fallback; empty means
        /// flatpak run --command=FreeCADCmd org.freecad.FreeCAD
        #[arg(long)]
        freecad_cli: Option<String>,
        /// Let FreeCAD make model.3mf of an imported STEP body when SolidCraft's export fails or
        /// times out (default true)
        #[arg(long)]
        freecad_fallback: Option<bool>,
        /// Parts the STEP import makes at the same time; 0 means the number of CPU cores (at
        /// most 6), 1 one after another. EDM_IMPORT_JOBS overrides it
        #[arg(long)]
        import_jobs: Option<usize>,
    },
    /// List the GPG secret keys that can sign release manifests
    GpgKeys,
    /// Project documents: specification, technical-documents, analysis-reports (no release)
    Doc {
        #[command(subcommand)]
        action: DocCommand,
    },
    /// The Build area (build/ of the project): items without release, edited in place
    Build {
        #[command(subcommand)]
        action: BuildCommand,
    },
    /// Move a part (e.g. one tagged tool or rig) into the Build area; it is deleted here
    MoveToBuild { project: PathBuf, number: String },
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
        /// Category tag, e.g. tool or rig
        #[arg(long, default_value = "")]
        category: String,
        #[arg(long, num_args = 0..)]
        files: Vec<PathBuf>,
    },
    Add {
        project: PathBuf,
        number: String,
        files: Vec<PathBuf>,
    },
    /// Add files to a released revision without revising it; they are marked "added after release"
    Addendum {
        project: PathBuf,
        number: String,
        revision: String,
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// Why the files were added
        #[arg(long, default_value = "")]
        note: String,
    },
    /// Start manufacturing data (M1.1) based on a released engineering revision
    MfgNew {
        project: PathBuf,
        number: String,
        /// The released engineering revision, e.g. A.1
        engineering: String,
        #[arg(long, default_value = "")]
        comment: String,
    },
    /// Add STL, GCODE, 3MF, STEP or other files to the in-work manufacturing revision
    MfgAdd {
        project: PathBuf,
        number: String,
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
    /// Remove a file from the in-work manufacturing revision
    MfgRemove {
        project: PathBuf,
        number: String,
        file: String,
    },
    /// Add an order item (standard part, supplier order number) to the in-work manufacturing revision, or remove one
    MfgOrder {
        project: PathBuf,
        number: String,
        #[arg(long, default_value = "")]
        supplier: String,
        #[arg(long, default_value = "")]
        order_number: String,
        /// Standard designation, e.g. "DIN 912 M3x8"
        #[arg(long, default_value = "")]
        standard: String,
        #[arg(long, default_value_t = 1)]
        qty: u32,
        #[arg(long, default_value = "")]
        url: String,
        #[arg(long, default_value = "")]
        note: String,
        /// Remove order item N (1-based, as listed by mfg-show) instead of adding one
        #[arg(long)]
        remove: Option<usize>,
    },
    /// Start the next manufacturing revision (M2.1) after a manufacturing release
    MfgRevise {
        project: PathBuf,
        number: String,
        /// Base it on another released engineering revision, e.g. B.1
        #[arg(long)]
        engineering: Option<String>,
        #[arg(long, default_value = "")]
        comment: String,
    },
    /// Show the manufacturing revisions, files and order items of a part
    MfgShow {
        project: PathBuf,
        number: String,
    },
    /// Release the in-work manufacturing revision (its engineering revision must be released)
    MfgRelease {
        project: PathBuf,
        number: String,
        /// The manufacturing revision, e.g. M1.2 (default: the latest)
        revision: Option<String>,
    },
    /// Check a released manufacturing revision against its manifest and signature
    MfgVerify {
        project: PathBuf,
        number: String,
        revision: String,
    },
    /// Write (or rewrite) the release form, manifest and signature of a released manufacturing revision
    MfgReleaseForm {
        project: PathBuf,
        number: String,
        revision: String,
    },
    /// Copy the manufacturing 3MF (or the engineering model.3mf) into a work folder for PrusaSlicer and lock it
    MfgCheckout {
        project: PathBuf,
        number: String,
        folder: PathBuf,
        /// Start PrusaSlicer on the 3MF
        #[arg(long)]
        open: bool,
    },
    /// Store the new or changed 3MF/GCODE/BGCODE/STL files of a work folder as the next manufacturing iteration
    MfgCheckin {
        project: PathBuf,
        folder: PathBuf,
    },
    /// Add files to a released manufacturing revision; they are marked "added after release"
    MfgAddendum {
        project: PathBuf,
        number: String,
        revision: String,
        #[arg(required = true)]
        files: Vec<PathBuf>,
        #[arg(long, default_value = "")]
        note: String,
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
        /// Only parts with this category, e.g. tool or rig
        #[arg(long, default_value = "")]
        category: String,
    },
    /// Set the category of a part, e.g. tool or rig; an empty value clears it
    Category {
        project: PathBuf,
        number: String,
        #[arg(default_value = "")]
        category: String,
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
        /// Also delete the parts and sub-assemblies the assembly contains; parts that are used
        /// elsewhere or named in a baseline stay
        #[arg(long)]
        with_contents: bool,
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
        /// Keep a part with several solid bodies as one part instead of a sub-assembly with one
        /// part per body
        #[arg(long)]
        no_split: bool,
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
    /// Check in all changed and new files of a workspace (the workspace is emptied afterwards)
    Checkin {
        project: PathBuf,
        workspace: PathBuf,
    },
    /// Empty a workspace, discarding changes that were never checked in (close SolidCraft first)
    WipeWorkspace {
        project: PathBuf,
        workspace: PathBuf,
        /// Really delete; without it only the files that would be deleted are listed
        #[arg(long)]
        yes: bool,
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

/// Prints what deleting an assembly with its contents did.
fn print_delete_tree(deleted: &[(String, PathBuf)], kept: &[(String, String)]) {
    for (number, moved) in deleted {
        println!("Deleted {number}; moved to {}", moved.display());
    }
    for (number, reason) in kept {
        println!("Kept {number}: {reason}");
    }
}

/// Prints the STEP import's progress: parts done and the parts being made now.
fn print_import_progress(done: usize, count: usize, running: &str) {
    if running.is_empty() {
        println!("[{done}/{count}] done");
    } else {
        println!("[{done}/{count}] {running}");
    }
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

/// Runs the `edm` command line with the process arguments (`edm <command> …`) and exits on error.
pub fn main() {
    run_with_args(std::env::args_os());
}

/// Runs the `edm` command line with `args`. The first item is the program name, as in
/// `std::env::args_os()`; help and usage always call it `edm`. Exits on error, and on `--help`.
pub fn run_with_args<I, T>(args: I)
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    let args = std::iter::once(std::ffi::OsString::from("edm"))
        .chain(args.into_iter().skip(1).map(Into::into));
    if let Err(error) = run(Cli::parse_from(args)) {
        eprintln!("error: {error:#}");
        process::exit(1);
    }
}

fn run_build(action: BuildCommand) -> Result<()> {
    let open = |project: &PathBuf| -> Result<Project> { build::build_project(&Project::open(project)?) };
    match action {
        BuildCommand::List { project } => {
            let project = Project::open(project)?;
            if !build::has_build(&project) {
                println!("No Build area yet (it is created with the first item)");
                return Ok(());
            }
            let build = build::build_project(&project)?;
            for part in build.list_parts()? {
                let kind = match part.kind {
                    PartKind::Part => "part",
                    PartKind::Assembly => "assembly",
                };
                let files = build.latest_revision(&part.number).map(|revision| revision.files.len()).unwrap_or(0);
                println!("{:<12} {:<9} {} ({files} file(s))", part.number, kind, part.name);
            }
        }
        BuildCommand::New { project, name, kind, description, files } => {
            let build = open(&project)?;
            let kind = match kind {
                Kind::Part => PartKind::Part,
                Kind::Assembly => PartKind::Assembly,
            };
            let stem = format!("{}_{}", build.next_part_number()?, slug(&name, "item"));
            let part = build.create_part(&name, kind, &stem, &description, &files)?;
            println!("Created Build item {} {}", part.number, part.name);
        }
        BuildCommand::Import { project, step, no_merge, no_split, subassembly } => {
            let mut options = ImportOptions {
                merge_identical: !no_merge,
                split_bodies: !no_split,
                root: None,
            };
            if let Some(name) = &subassembly {
                let structure = read_structure(&step, &options)?;
                options.root = Some(
                    structure
                        .find(name)
                        .with_context(|| format!("no product called {name} in {}", step.display()))?,
                );
            }
            let build = open(&project)?;
            let report = import_step(&build, &step, &options, print_import_progress)?;
            for warning in &report.warnings {
                eprintln!("warning: {warning}");
            }
            for part in &report.created {
                println!("Created Build item {} {}", part.number, part.name);
            }
            println!("Top level: {}", report.top.join(", "));
        }
        BuildCommand::Add { project, number, files } => {
            let revision = build::replace_files(&open(&project)?, &number, &files)?;
            println!("Updated {number} ({} file(s))", revision.files.len());
        }
        BuildCommand::Remove { project, number, file } => {
            build::remove_file(&open(&project)?, &number, &file)?;
            println!("Removed {file} from {number}");
        }
        BuildCommand::Delete { project, number, with_contents: false } => {
            let target = open(&project)?.delete_part(&number)?;
            println!("Deleted {number}; moved to {}", target.display());
        }
        BuildCommand::Delete { project, number, with_contents: true } => {
            let (deleted, kept) = open(&project)?.delete_tree(&number)?;
            print_delete_tree(&deleted, &kept);
        }
        BuildCommand::Previews { project, number } => {
            let build = open(&project)?;
            build::regenerate_previews(&build, &number)?;
            println!("Generated previews in {}", build::item_dir(&build, &number)?.display());
        }
    }
    Ok(())
}

fn run(cli: Cli) -> Result<()> {
    match cli.command {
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
                ..ProjectConfig::default()
            };
            Project::initialize(&project, config)?;
            println!("Initialized project at {}", project.display());
        }
        Command::Settings {
            project,
            name,
            user,
            gpg_key,
            prusaslicer,
            solidcraft_app,
            solidcraft_cli,
            freecad_cli,
            freecad_fallback,
            import_jobs,
        } => {
            let mut project = Project::open(project)?;
            let mut config = project.config.clone();
            let changed = name.is_some()
                || user.is_some()
                || gpg_key.is_some()
                || prusaslicer.is_some()
                || solidcraft_app.is_some()
                || solidcraft_cli.is_some()
                || freecad_cli.is_some()
                || freecad_fallback.is_some()
                || import_jobs.is_some();
            if let Some(jobs) = import_jobs {
                config.import_jobs = jobs;
            }
            if let Some(command) = freecad_cli {
                config.freecad_cli = command.trim().to_owned();
            }
            if let Some(fallback) = freecad_fallback {
                config.freecad_fallback = fallback;
            }
            if let Some(command) = solidcraft_app {
                config.solidcraft_app = command.trim().to_owned();
            }
            if let Some(command) = solidcraft_cli {
                config.solidcraft_cli = match command.trim() {
                    "" => ProjectConfig::default().solidcraft_cli,
                    command => command.to_owned(),
                };
            }
            if let Some(command) = prusaslicer {
                config.prusaslicer = command.trim().to_owned();
            }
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
            println!(
                "solidcraft_app {}",
                if config.solidcraft_app.is_empty() {
                    detect_app().map_or("(not found)".to_owned(), |found| format!("(found: {found})"))
                } else {
                    config.solidcraft_app.clone()
                }
            );
            println!("solidcraft_cli {}", config.solidcraft_cli);
            println!(
                "prusaslicer {}",
                if config.prusaslicer.is_empty() {
                    format!(
                        "(default: {}{})",
                        slicer::DEFAULT_PRUSASLICER,
                        slicer::detect_prusaslicer().map_or(String::new(), |found| format!("; found: {found}"))
                    )
                } else {
                    config.prusaslicer.clone()
                }
            );
            println!(
                "freecad_fallback {}",
                if config.freecad_fallback { "on (FreeCAD makes model.3mf when SolidCraft can't)" } else { "off" }
            );
            println!(
                "freecad_cli {}",
                if config.freecad_cli.is_empty() {
                    format!("(default: {})", crate::core::freecad::DEFAULT_FREECAD_CLI)
                } else {
                    config.freecad_cli.clone()
                }
            );
            println!(
                "import_jobs {}{}",
                crate::core::step_import::import_jobs(config),
                if config.import_jobs == 0 { " (automatic: CPU cores, at most 6)" } else { "" }
            );
        }
        Command::Doc { action } => match action {
            DocCommand::List { project, category } => {
                let project = Project::open(project)?;
                let documents = docs::documents(&project, category)?;
                if documents.is_empty() {
                    println!("No documents in {}", category.title());
                }
                for document in documents {
                    let added = if document.added.is_empty() { "-".to_owned() } else { local_time(&document.added) };
                    let replaced = match document.replaced.len() {
                        0 => String::new(),
                        count => format!(" (replaced {count}x)"),
                    };
                    println!("{:<40} {added}  {:<12} {}{replaced}", document.name, document.user, document.note);
                }
            }
            DocCommand::Add { project, category, files, note } => {
                let project = Project::open(project)?;
                for document in docs::add_documents(&project, category, &files, &note)? {
                    println!("Added {} to {}", document.name, category.title());
                }
            }
            DocCommand::Replace { project, category, name, file, note } => {
                let project = Project::open(project)?;
                let document = docs::replace_document(&project, category, &name, &file, &note)?;
                let old = document.replaced.last().map(|old| old.stored_as.clone()).unwrap_or_default();
                println!("Replaced {} in {}; the old file is .replaced/{old}", document.name, category.title());
            }
            DocCommand::Path { project, category, name } => {
                let project = Project::open(project)?;
                let folder = docs::category_dir(&project, category);
                if let Some(name) = name {
                    let path = docs::document_path(&project, category, &name);
                    anyhow::ensure!(path.is_file(), "{name} is not in {}", category.title());
                } else {
                    std::fs::create_dir_all(&folder)?;
                }
                println!("{}", folder.display());
            }
            DocCommand::Delete { project, category, name } => {
                let project = Project::open(project)?;
                let target = docs::delete_document(&project, category, &name)?;
                println!("Deleted {name}; moved to {}", target.display());
            }
        },
        Command::Build { action } => run_build(action)?,
        Command::MoveToBuild { project, number } => {
            let item = build::move_to_build(&Project::open(project)?, &number)?;
            println!("Moved {number} to Build as {} {}; the part was moved to deleted/", item.number, item.name);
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
            for info in &report.info {
                println!("  info: {info}");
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
            category,
            files,
        } => {
            let project = Project::open(project)?;
            let kind = match kind {
                Kind::Part => PartKind::Part,
                Kind::Assembly => PartKind::Assembly,
            };
            let mut part = project.create_part(&name, kind, &stem, &description, &files)?;
            if !category.trim().is_empty() {
                part = project.set_category(&part.number, &category)?;
            }
            println!("Created {} {} at revision A.1", part.number, part.name);
        }
        Command::ImportStep {
            project,
            step,
            no_merge,
            no_split,
            dry_run,
            subassembly,
        } => {
            let mut options = ImportOptions {
                merge_identical: !no_merge,
                split_bodies: !no_split,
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
                let report = import_step(&project, &step, &options, print_import_progress)?;
                for warning in &report.warnings {
                    eprintln!("warning: {warning}");
                }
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
        Command::Addendum {
            project,
            number,
            revision,
            files,
            note,
        } => {
            let project = Project::open(project)?;
            for item in addenda::add_addenda(&project, &number, &revision, &files, &note)? {
                println!("Added {} to {number} {revision} (added after release)", item.name);
            }
        }
        Command::MfgNew {
            project,
            number,
            engineering,
            comment,
        } => {
            let revision = manufacturing::create_mfg(&Project::open(project)?, &number, &engineering, &comment)?;
            println!("Started {number} {} based on {}", revision.id, revision.engineering);
        }
        Command::MfgAdd {
            project,
            number,
            files,
        } => {
            let revision = manufacturing::add_mfg_files(&Project::open(project)?, &number, &files)?;
            println!("Updated {number} {} ({} file(s))", revision.id, revision.files.len());
        }
        Command::MfgRemove {
            project,
            number,
            file,
        } => {
            let revision = manufacturing::remove_mfg_file(&Project::open(project)?, &number, &file)?;
            println!("Removed {file} from {number} {}", revision.id);
        }
        Command::MfgOrder {
            project,
            number,
            supplier,
            order_number,
            standard,
            qty,
            url,
            note,
            remove,
        } => {
            let project = Project::open(project)?;
            let revision = match remove {
                Some(index) => {
                    anyhow::ensure!(index >= 1, "order items are numbered from 1");
                    manufacturing::remove_order_item(&project, &number, index - 1)?
                }
                None => manufacturing::add_order_item(
                    &project,
                    &number,
                    OrderItem {
                        supplier,
                        order_number,
                        standard,
                        qty,
                        url,
                        note,
                    },
                )?,
            };
            println!("{number} {} has {} order item(s)", revision.id, revision.order_items.len());
        }
        Command::MfgRevise {
            project,
            number,
            engineering,
            comment,
        } => {
            let revision =
                manufacturing::revise_mfg(&Project::open(project)?, &number, engineering.as_deref(), &comment)?;
            println!("Started {number} {} based on {}", revision.id, revision.engineering);
        }
        Command::MfgShow { project, number } => {
            let project = Project::open(project)?;
            let revisions = manufacturing::mfg_revisions(&project, &number)?;
            if revisions.is_empty() {
                println!("{number} has no manufacturing data yet (mfg-new starts it from a released revision)");
            }
            if let Some(folder) = manufacturing::mfg_lock_owner(&project, &number) {
                println!("Checked out to {}", folder.display());
            }
            for revision in &revisions {
                let engineering = project
                    .revision(&number, &revision.engineering)
                    .map(|eng| format!("{:?}", eng.state))
                    .unwrap_or_else(|_| "missing".to_owned());
                println!(
                    "  {} {:?}  based on {} ({engineering})  {}",
                    revision.id, revision.state, revision.engineering, revision.comment
                );
                for file in &revision.files {
                    println!("    {}  {}", file.name, &file.sha256[..file.sha256.len().min(12)]);
                }
                for (index, item) in revision.order_items.iter().enumerate() {
                    println!(
                        "    order {}: {} × {} {} {}{}{}",
                        index + 1,
                        item.qty,
                        item.standard,
                        item.supplier,
                        item.order_number,
                        if item.url.is_empty() { String::new() } else { format!("  {}", item.url) },
                        if item.note.is_empty() { String::new() } else { format!("  ({})", item.note) }
                    );
                }
            }
        }
        Command::MfgRelease {
            project,
            number,
            revision,
        } => {
            let project = Project::open(project)?;
            let revision = match revision {
                Some(revision) => revision,
                None => manufacturing::latest_mfg(&project, &number)?
                    .with_context(|| format!("{number} has no manufacturing revision"))?
                    .id,
            };
            let outcome = manufacturing::release_mfg(&project, &number, &revision)?;
            println!(
                "Released {number} {} (based on {})",
                outcome.revision.id, outcome.revision.engineering
            );
            for warning in &outcome.warnings {
                eprintln!("warning: {warning}");
            }
            print_release_record(&outcome.record);
        }
        Command::MfgVerify {
            project,
            number,
            revision,
        } => {
            let report = release::verify_mfg_release(&Project::open(project)?, &number, &revision)?;
            for problem in &report.problems {
                println!("  problem: {problem}");
            }
            for info in &report.info {
                println!("  info: {info}");
            }
            println!("{}", report.summary());
            if !report.ok() {
                process::exit(2);
            }
        }
        Command::MfgReleaseForm {
            project,
            number,
            revision,
        } => {
            let record = release::write_mfg_release_record(&Project::open(project)?, &number, &revision)?;
            print_release_record(&Ok(record));
        }
        Command::MfgCheckout {
            project,
            number,
            folder,
            open,
        } => {
            let project = Project::open(project)?;
            let model = slicer::mfg_checkout(&project, &number, &folder)?;
            println!("Checked out {number} to {}", folder.display());
            println!("Open {} in PrusaSlicer, save the project and export the G-code into that folder, then run mfg-checkin", model.display());
            if open {
                slicer::open_in_prusaslicer(&project, &model)?;
                println!("Opened in PrusaSlicer");
            }
        }
        Command::MfgCheckin { project, folder } => {
            let checkin = slicer::mfg_checkin(&Project::open(project)?, &folder)?;
            match &checkin.revision {
                Some(revision) => println!(
                    "Stored {} {}: {}",
                    checkin.number,
                    revision.id,
                    checkin.stored.join(", ")
                ),
                None => println!("No changes in {}; nothing stored", folder.display()),
            }
            for hint in &checkin.hints {
                eprintln!("hint: {hint}");
            }
        }
        Command::MfgAddendum {
            project,
            number,
            revision,
            files,
            note,
        } => {
            let project = Project::open(project)?;
            for item in manufacturing::add_mfg_addenda(&project, &number, &revision, &files, &note)? {
                println!("Added {} to {number} {revision} (added after release)", item.name);
            }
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
        Command::List {
            project,
            config,
            category,
        } => {
            let project = Project::open(project)?;
            for part in project.list_parts()? {
                if !part.has_category(&category) {
                    continue;
                }
                let tag = if part.category.is_empty() {
                    String::new()
                } else {
                    format!("  [{}]", part.category)
                };
                let Ok(revision) = select_revision(&project, &part.number, &config) else {
                    println!("{}  {}  -{tag}", part.number, part.name);
                    continue;
                };
                let from = part
                    .origin
                    .as_ref()
                    .map(|origin| format!("  (from {})", origin.project_name))
                    .unwrap_or_default();
                println!(
                    "{}  {}  {} {:?}{from}{tag}",
                    part.number, part.name, revision.id, revision.state
                );
            }
        }
        Command::Category {
            project,
            number,
            category,
        } => {
            let part = Project::open(project)?.set_category(&number, &category)?;
            if part.category.is_empty() {
                println!("{number} has no category now");
            } else {
                println!("{number} is now in category {}", part.category);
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
            if !part.category.is_empty() {
                println!("Category: {}", part.category);
            }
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
                let directory = project.revision_dir(&number, &revision.id);
                for file in &revision.files {
                    let lower = file.name.to_ascii_lowercase();
                    if lower.ends_with(".step") || lower.ends_with(".stp") {
                        let schema = crate::core::stepfile::step_schema(directory.join(&file.name))
                            .map_or_else(|| "STEP (no schema in the header)".to_owned(), |schema| schema.label());
                        println!("    {}  {schema}", file.name);
                    }
                    if lower.ends_with(".3mf") && crate::core::freecad::made_by_freecad(directory.join(&file.name)) {
                        println!("    {}  made with FreeCAD (SolidCraft's 3MF export failed)", file.name);
                    }
                    if lower.ends_with(".3mf")
                        && crate::core::assembly_mesh::assembled_from_parts(directory.join(&file.name))
                    {
                        println!("    {}  assembled from part meshes (SolidCraft's 3MF export failed)", file.name);
                    }
                }
                for item in addenda::addenda(&project, &number, &revision.id)? {
                    let note = if item.note.is_empty() {
                        String::new()
                    } else {
                        format!("  {}", item.note)
                    };
                    println!(
                        "    + {}  added after release by {} at {}{note}",
                        item.name,
                        item.user,
                        local_time(&item.added)
                    );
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
            with_contents,
        } => {
            let project = Project::open(project)?;
            if with_contents {
                let (deleted, kept) = delete_tree(&project, &number, workspace.as_deref(), discard)?;
                print_delete_tree(&deleted, &kept);
            } else {
                let moved = delete_part(&project, &number, workspace.as_deref(), discard)?;
                println!("Deleted {number}; its files were moved to {}", moved.display());
            }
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
            for note in &report.notes {
                println!("Note: {note}");
            }
            print_parent_updates(&report.parents);
            if !report.cleaned.is_empty() {
                println!("Removed from the workspace: {}", report.cleaned.join(", "));
            }
            for file in &report.left_over {
                println!("Left in the workspace (not tracked): {}", file.display());
            }
        }
        Command::WipeWorkspace { project, workspace, yes } => {
            let project = Project::open(project)?;
            let preview = if yes { wipe_workspace(&project, &workspace)? } else { wipe_preview(&project, &workspace)? };
            let verb = if yes { "Deleted" } else { "Would delete" };
            for file in &preview.changed {
                println!("{verb} (changes not checked in): {}", file.display());
            }
            for file in &preview.untracked {
                println!("{verb} (not tracked): {}", file.display());
            }
            println!(
                "{verb} {} tracked file(s); {} part(s) {}: {}",
                preview.tracked,
                preview.parts.len(),
                if yes { "unlocked" } else { "would be unlocked" },
                preview.parts.join(", ")
            );
            if !yes {
                println!("Close SolidCraft first, then run again with --yes to wipe {}", workspace.display());
            }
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
            if let Some(problem) = generate_previews(&project.config, dir.join(&model.name), &dir)? {
                eprintln!("warning: {problem}");
            }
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
