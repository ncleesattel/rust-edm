use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use super::ProjectConfig;

const DESKTOP_ENTRY: &str = "io.tangencylabs.solidcraft.desktop";

/// Seconds a preview may take before SolidCraft is stopped, unless `EDM_PREVIEW_TIMEOUT` says
/// otherwise. Its mesh export can hang on some imported bodies.
const PREVIEW_TIMEOUT_SECONDS: u64 = 120;

fn preview_timeout() -> Duration {
    let seconds = std::env::var("EDM_PREVIEW_TIMEOUT")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|seconds| *seconds > 0)
        .unwrap_or(PREVIEW_TIMEOUT_SECONDS);
    Duration::from_secs(seconds)
}

/// Makes `model.3mf` and `iso.png` in `output_dir`; see [`generate_previews_to`].
pub fn generate_previews(
    config: &ProjectConfig,
    model: impl AsRef<Path>,
    output_dir: impl AsRef<Path>,
) -> Result<Option<String>> {
    let output_dir = output_dir.as_ref();
    generate_previews_to(
        config,
        model,
        output_dir.join("model.3mf"),
        output_dir.join("iso.png"),
    )
}

/// Makes the ISO image and then the 3MF mesh of `model`. An error means no image was made;
/// `Ok(Some(problem))` that something went wrong with the 3MF: when SolidCraft's export fails
/// or does not finish, FreeCAD meshes the imported STEP body instead (if the project allows it,
/// see [`super::freecad`]); when that is not possible either, `model_3mf` does not exist
/// afterwards (an old one is removed so it does not show outdated geometry).
pub fn generate_previews_to(
    config: &ProjectConfig,
    model: impl AsRef<Path>,
    model_3mf: impl AsRef<Path>,
    iso_png: impl AsRef<Path>,
) -> Result<Option<String>> {
    let freecad = config
        .freecad_fallback
        .then(|| super::freecad::cli_command(&config.freecad_cli));
    previews_within(
        Path::new(&config.solidcraft_cli),
        model.as_ref(),
        model_3mf.as_ref(),
        iso_png.as_ref(),
        preview_timeout(),
        freecad,
    )
}

fn previews_within(
    cli: &Path,
    model: &Path,
    model_3mf: &Path,
    iso_png: &Path,
    timeout: Duration,
    freecad: Option<&str>,
) -> Result<Option<String>> {
    run_within(
        cli,
        &[
            "snapshot",
            "--in",
            path_arg(model)?,
            "--out",
            path_arg(&iso_png)?,
            "--view",
            "iso",
        ],
        timeout,
    )
    .context("making the ISO image")?;
    let mesh = run_within(
        cli,
        &[
            "run",
            "--in",
            path_arg(model)?,
            "--out",
            path_arg(&model_3mf)?,
        ],
        timeout,
    )
    .and_then(|stderr| {
        let skipped = skipped_bodies(&stderr);
        ensure!(
            skipped.is_empty(),
            "SolidCraft left {} out of the 3MF: {}",
            if skipped.len() == 1 { "a body" } else { "bodies" },
            skipped.join("; ")
        );
        Ok(())
    });
    let Err(error) = mesh else {
        return Ok(None);
    };
    let _ = fs::remove_file(model_3mf);
    if super::assembly_mesh::is_assembly(model) {
        return Ok(Some(match super::assembly_mesh::join_part_meshes(model, model_3mf) {
            Ok(notes) if notes.is_empty() => format!(
                "SolidCraft could not make model.3mf ({error:#}); rust-edm assembled it from the part meshes instead"
            ),
            Ok(notes) => format!(
                "SolidCraft could not make model.3mf ({error:#}); rust-edm assembled it from the part meshes instead, leaving out {}",
                notes.join("; ")
            ),
            Err(joined) => {
                let _ = fs::remove_file(model_3mf);
                format!("no model.3mf: {error:#}; could not assemble it from the part meshes: {joined:#}")
            }
        }));
    }
    let Some(freecad) = freecad else {
        return Ok(Some(format!("no model.3mf: {error:#}")));
    };
    match super::freecad::mesh_imported_model(freecad, model, model_3mf, timeout) {
        Ok(()) => Ok(Some(format!(
            "SolidCraft could not make model.3mf ({error:#}); FreeCAD made it from the imported STEP body instead"
        ))),
        Err(fallback) => {
            let _ = fs::remove_file(model_3mf);
            Ok(Some(format!(
                "no model.3mf: {error:#}; no FreeCAD fallback: {fallback:#}"
            )))
        }
    }
}

/// Runs the SolidCraft CLI for a preview, stopping it when it takes longer than the preview
/// timeout.
pub fn run(cli: &Path, arguments: &[&str]) -> Result<()> {
    run_within(cli, arguments, preview_timeout()).map(|_| ())
}

/// The bodies SolidCraft's mesh export reports as skipped (`<file>: warning: <body>: skipped:
/// meshing failed (...)`): it still succeeds, but they are missing from the mesh.
fn skipped_bodies(stderr: &str) -> Vec<String> {
    stderr
        .lines()
        .filter(|line| line.contains(": skipped:"))
        .map(|line| {
            let line = line.split_once("warning:").map_or(line, |(_, rest)| rest).trim();
            let short: String = line.chars().take(200).collect();
            if short.len() < line.len() { format!("{short}…") } else { short }
        })
        .collect()
}

/// Runs the SolidCraft CLI with a time limit; returns its error output (warnings).
fn run_within(cli: &Path, arguments: &[&str], timeout: Duration) -> Result<String> {
    let mut command = Command::new(cli);
    command.args(arguments);
    run_command_within(
        command,
        &format!("SolidCraft CLI {}", cli.display()),
        "SolidCraft CLI",
        arguments.first().copied().unwrap_or_default(),
        timeout,
    )
}

/// Runs `command` (stdout discarded, stderr kept for the error and returned on success),
/// stopping it after `timeout`.
pub(crate) fn run_command_within(
    mut command: Command,
    starting: &str,
    tool: &str,
    step: &str,
    timeout: Duration,
) -> Result<String> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("starting {starting}"))?;
    let mut stderr = child.stderr.take();
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(stderr) = stderr.as_mut() {
            let _ = stderr.read_to_string(&mut text);
        }
        text
    });
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            bail!(
                "{tool} did not finish `{step}` within {} s and was stopped (EDM_PREVIEW_TIMEOUT sets the limit)",
                timeout.as_secs()
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let stderr = reader.join().unwrap_or_default();
    ensure!(status.success(), "{tool} failed: {}", stderr.trim());
    Ok(stderr)
}

pub fn run_script(
    cli: impl AsRef<Path>,
    working_directory: impl AsRef<Path>,
    script: &serde_json::Value,
    output: impl AsRef<Path>,
) -> Result<()> {
    let working_directory = working_directory.as_ref();
    let output = output.as_ref();
    fs::create_dir_all(working_directory)?;
    let script_path = output.with_extension("edm-script.json");
    fs::write(&script_path, serde_json::to_vec_pretty(script)?)?;
    let args = ["run", path_arg(&script_path)?, "--save", path_arg(output)?];
    let result = run_in(cli.as_ref(), &args, working_directory);
    let _ = fs::remove_file(script_path);
    result
}

/// Has SolidCraft read the designs an assembly links to again (`component.update_links`) and
/// saves the result over `model`. An assembly keeps its own copy of every linked part's bodies,
/// so after its links are pointed at newer part revisions this is what makes the file, and the
/// previews made from it, show the new geometry. The design is saved next to `model` (SolidCraft
/// stores link paths relative to the saved file) and then renamed over it. Returns the names of
/// the components SolidCraft could not read; they keep their old bodies.
pub fn update_links(cli: impl AsRef<Path>, model: impl AsRef<Path>) -> Result<Vec<String>> {
    let model = fs::canonicalize(model.as_ref())
        .with_context(|| format!("finding {}", model.as_ref().display()))?;
    let model = model.as_path();
    let directory = model.parent().unwrap_or(Path::new("/"));
    let script = model.with_extension("edm-update-links.json");
    let saved = model.with_extension("edm-updated.sc");
    let results = model.with_extension("edm-update-links-results.json");
    fs::write(
        &script,
        serde_json::to_vec_pretty(&json!([{"command":"component.update_links"}]))?,
    )?;
    let result = run_in(
        cli.as_ref(),
        &[
            "run",
            path_arg(&script)?,
            "--in",
            path_arg(model)?,
            "--save",
            path_arg(&saved)?,
            "--quiet",
            "--results",
            "--json-out",
            path_arg(&results)?,
        ],
        directory,
    );
    let _ = fs::remove_file(&script);
    let output = fs::read(&results).ok();
    let _ = fs::remove_file(&results);
    if let Err(error) = result {
        let _ = fs::remove_file(&saved);
        return Err(error);
    }
    ensure!(saved.is_file(), "SolidCraft did not save {}", saved.display());
    fs::rename(&saved, model)
        .with_context(|| format!("replacing {} with the updated design", model.display()))?;
    let failed = output
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .map(|value| {
            let results = match &value {
                Value::Array(items) => items.clone(),
                Value::Object(object) => object
                    .get("results")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_else(|| vec![value.clone()]),
                _ => Vec::new(),
            };
            results
                .iter()
                .filter_map(|result| result.get("failed").and_then(Value::as_array))
                .flatten()
                .map(|failed| {
                    failed
                        .get("name")
                        .or_else(|| failed.get("component"))
                        .map(|name| name.as_str().map_or_else(|| name.to_string(), str::to_owned))
                        .unwrap_or_else(|| failed.to_string())
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(failed)
}

fn run_in(cli: &Path, arguments: &[&str], working_directory: &Path) -> Result<()> {
    let output = Command::new(cli)
        .current_dir(working_directory)
        .args(arguments)
        .output()
        .with_context(|| format!("starting SolidCraft CLI {}", cli.display()))?;
    ensure!(
        output.status.success(),
        "SolidCraft CLI failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

fn path_arg(path: &Path) -> Result<&str> {
    path.to_str().context("SolidCraft path is not valid UTF-8")
}

pub fn metadata_command(number: &str, revision: &str, description: &str) -> Value {
    json!({
        "command":"document.metadata.set",
        "params":{"values":{"part_number":number,"revision":revision,"description":description}}
    })
}

/// Creates an assembly file next to its components; each component is inserted at the origin.
pub fn create_assembly_file(
    cli: impl AsRef<Path>,
    output: impl AsRef<Path>,
    number: &str,
    description: &str,
    components: &[(PathBuf, String)],
) -> Result<()> {
    let output = output.as_ref();
    let directory = output
        .parent()
        .context("assembly file has no parent folder")?;
    let mut commands = Vec::new();
    for (path, name) in components {
        let path = path
            .canonicalize()
            .with_context(|| format!("component file {} not found", path.display()))?;
        commands.push(json!({
            "command":"component.insert_design",
            "params":{"path":path_arg(&path)?,"name":name}
        }));
    }
    commands.push(metadata_command(number, "A.1", description));
    run_script(cli, directory, &json!({ "commands": commands }), output)
}

/// Returns the SolidCraft desktop application command line, as given by its `.desktop` entry.
pub fn detect_app() -> Option<String> {
    let directories = application_dirs();
    for directory in &directories {
        let entry = directory.join(DESKTOP_ENTRY);
        if let Some(exec) = desktop_exec(&entry) {
            return Some(exec);
        }
    }
    find_desktop_exec(&directories, |name| name.contains("solidcraft"))
}

/// The `Exec=` line of the first `.desktop` entry whose lower-case file name matches.
pub(crate) fn find_desktop_exec(directories: &[PathBuf], matches: impl Fn(&str) -> bool) -> Option<String> {
    for directory in directories {
        let Ok(entries) = fs::read_dir(directory) else {
            continue;
        };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if matches(&name) && name.ends_with(".desktop") {
                if let Some(exec) = desktop_exec(&entry.path()) {
                    return Some(exec);
                }
            }
        }
    }
    None
}

/// The XDG `applications` folders, user first (flatpak exports included).
pub(crate) fn application_dirs() -> Vec<PathBuf> {
    let mut directories = Vec::new();
    match std::env::var_os("XDG_DATA_HOME") {
        Some(path) if !path.is_empty() => directories.push(PathBuf::from(path)),
        _ => {
            if let Some(home) = std::env::var_os("HOME") {
                directories.push(PathBuf::from(home).join(".local/share"));
            }
        }
    }
    let data_dirs = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".to_owned());
    directories.extend(data_dirs.split(':').map(PathBuf::from));
    directories
        .into_iter()
        .map(|directory| directory.join("applications"))
        .collect()
}

fn desktop_exec(path: &Path) -> Option<String> {
    let content = fs::read_to_string(path).ok()?;
    let mut in_main_section = false;
    for line in content.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_main_section = line == "[Desktop Entry]";
        } else if in_main_section {
            if let Some(exec) = line.strip_prefix("Exec=") {
                let arguments = exec_arguments(exec);
                if !arguments.is_empty() {
                    return Some(exec.trim().to_owned());
                }
            }
        }
    }
    None
}

/// Splits a desktop-entry style command line and drops field codes such as `%F`.
pub fn exec_arguments(command: &str) -> Vec<String> {
    let mut arguments = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut started = false;
    let mut characters = command.trim().chars();
    while let Some(character) = characters.next() {
        match character {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            '\\' if quoted => {
                if let Some(next) = characters.next() {
                    current.push(next);
                }
            }
            ' ' | '\t' if !quoted => {
                if started {
                    arguments.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            _ => {
                current.push(character);
                started = true;
            }
        }
    }
    if started {
        arguments.push(current);
    }
    arguments
        .into_iter()
        .filter(|argument| !(argument.len() == 2 && argument.starts_with('%') && argument != "%%"))
        .map(|argument| argument.replace("%%", "%"))
        .collect()
}

/// Uses the configured application, or the one found through the desktop entry.
pub fn resolve_app(configured: &str) -> Result<String> {
    if !configured.trim().is_empty() {
        return Ok(configured.trim().to_owned());
    }
    detect_app().context(
        "SolidCraft application not found; set its command in the project settings (edm settings --solidcraft-app)",
    )
}

/// Starts the SolidCraft desktop application with a file, without waiting for it to exit.
pub fn open_in_app(app: &str, file: impl AsRef<Path>) -> Result<()> {
    let file = file.as_ref();
    ensure!(file.is_file(), "{} does not exist", file.display());
    let arguments = exec_arguments(app);
    let (program, rest) = arguments
        .split_first()
        .context("SolidCraft application command is empty")?;
    spawn_detached(
        Command::new(program)
            .args(rest)
            .arg(file)
            .current_dir(file.parent().unwrap_or(Path::new("."))),
    )
    .with_context(|| format!("starting SolidCraft ({program})"))
}

/// Opens a file or folder with the desktop's default application.
pub fn open_with_default(path: impl AsRef<Path>) -> Result<()> {
    let path = path.as_ref();
    ensure!(path.exists(), "{} does not exist", path.display());
    spawn_detached(Command::new("xdg-open").arg(path)).context("starting xdg-open")
}

pub(crate) fn spawn_detached(command: &mut Command) -> Result<()> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn a_hanging_3mf_export_is_stopped_and_the_image_kept() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let cli = temp.path().join("solidcraft-cli");
        // `snapshot` writes its --out at once, `run` hangs like SolidCraft's mesh export can.
        fs::write(
            &cli,
            "#!/bin/sh\nif [ \"$1\" = snapshot ]; then echo png > \"$5\"; exit 0; fi\nexec sleep 30\n",
        )?;
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o755))?;
        let model = temp.path().join("model.sc");
        fs::write(&model, "design")?;
        let (model_3mf, iso_png) = (temp.path().join("model.3mf"), temp.path().join("iso.png"));
        fs::write(&model_3mf, "old mesh")?;
        let started = Instant::now();
        let problem = previews_within(&cli, &model, &model_3mf, &iso_png, Duration::from_millis(500), None)?;
        assert!(started.elapsed() < Duration::from_secs(10), "the export was not stopped");
        let problem = problem.expect("the 3MF export is reported");
        assert!(problem.contains("did not finish `run`"), "{problem}");
        assert!(iso_png.is_file());
        assert!(!model_3mf.exists(), "an outdated model.3mf is removed");
        // A modelled part (no imported STEP body) can't fall back on FreeCAD.
        let freecad = crate::core::freecad::tests::write_fake_freecad(temp.path(), "FreeCAD")?;
        let problem = previews_within(&cli, &model, &model_3mf, &iso_png, Duration::from_millis(500), freecad.to_str())?
            .expect("reported");
        assert!(problem.contains("no FreeCAD fallback"), "{problem}");
        assert!(!model_3mf.exists());
        Ok(())
    }

    #[test]
    fn freecad_meshes_an_imported_body_when_solidcraft_times_out() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let cli = temp.path().join("solidcraft-cli");
        fs::write(
            &cli,
            "#!/bin/sh\nif [ \"$1\" = snapshot ]; then echo png > \"$5\"; exit 0; fi\nexec sleep 30\n",
        )?;
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o755))?;
        let model = temp.path().join("model.sc");
        fs::write(
            &model,
            crate::core::freecad::tests::sc_with(
                r#"[{"type":"import","step_blob":"blobs/a.step"}]"#,
                &[("blobs/a.step", "ISO-10303-21;")],
            ),
        )?;
        let freecad = crate::core::freecad::tests::write_fake_freecad(temp.path(), "FreeCAD")?;
        let (model_3mf, iso_png) = (temp.path().join("model.3mf"), temp.path().join("iso.png"));
        let problem = previews_within(&cli, &model, &model_3mf, &iso_png, Duration::from_millis(500), freecad.to_str())?
            .expect("the fallback is reported");
        assert!(problem.contains("FreeCAD made it"), "{problem}");
        assert!(iso_png.is_file());
        assert!(crate::core::freecad::made_by_freecad(&model_3mf));
        Ok(())
    }

    #[test]
    fn a_body_left_out_of_the_3mf_counts_as_a_failed_export() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let cli = temp.path().join("solidcraft-cli");
        // `run` succeeds but reports a body it could not mesh, like SolidCraft 0.45.
        fs::write(
            &cli,
            "#!/bin/sh\nif [ \"$1\" = snapshot ]; then echo png > \"$5\"; exit 0; fi\n\
             echo mesh > \"$5\"\n\
             echo \"$5: warning: Körper14: skipped: meshing failed (edge 31: more than 20000 nodes)\" >&2\n\
             echo \"$5: warning: Körper17: face 0: smallest angle 0.98°\" >&2\nexit 0\n",
        )?;
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o755))?;
        let model = temp.path().join("model.sc");
        fs::write(
            &model,
            crate::core::freecad::tests::sc_with(
                r#"[{"type":"import","step_blob":"blobs/a.step"}]"#,
                &[("blobs/a.step", "ISO-10303-21;")],
            ),
        )?;
        let (model_3mf, iso_png) = (temp.path().join("model.3mf"), temp.path().join("iso.png"));
        let problem = previews_within(&cli, &model, &model_3mf, &iso_png, Duration::from_secs(20), None)?
            .expect("the missing body is reported");
        assert!(problem.contains("left a body out") && problem.contains("Körper14"), "{problem}");
        assert!(!problem.contains("Körper17"), "{problem}");
        assert!(!model_3mf.exists(), "an incomplete model.3mf is removed");
        let freecad = crate::core::freecad::tests::write_fake_freecad(temp.path(), "FreeCAD")?;
        let problem = previews_within(&cli, &model, &model_3mf, &iso_png, Duration::from_secs(20), freecad.to_str())?
            .expect("the fallback is reported");
        assert!(problem.contains("FreeCAD made it"), "{problem}");
        assert!(crate::core::freecad::made_by_freecad(&model_3mf));
        Ok(())
    }

    #[test]
    fn splits_desktop_exec_lines_and_drops_field_codes() {
        assert_eq!(
            exec_arguments("/opt/SolidCraft.AppImage %F"),
            ["/opt/SolidCraft.AppImage"]
        );
        assert_eq!(
            exec_arguments(r#""/opt/Solid Craft/app" --new-window %U 100%%"#),
            ["/opt/Solid Craft/app", "--new-window", "100%"]
        );
        assert!(exec_arguments("  ").is_empty());
    }

    #[test]
    fn reads_exec_from_the_desktop_entry_section_only() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let entry = temp.path().join("solidcraft.desktop");
        fs::write(
            &entry,
            "[Desktop Entry]\nName=SolidCraft\nExec=/apps/solidcraft.AppImage %F\n[Desktop Action New]\nExec=/other\n",
        )?;
        assert_eq!(
            desktop_exec(&entry).as_deref(),
            Some("/apps/solidcraft.AppImage %F")
        );
        Ok(())
    }
}
