//! FreeCAD as a stand-in for SolidCraft's 3MF export. SolidCraft's mesh export can fail or hang
//! on some imported STEP bodies; FreeCAD (`FreeCADCmd`, headless) then meshes the STEP body the
//! SolidCraft model holds. Its 3MF names `FreeCAD` as the application, which is how the Files
//! view tells such a `model.3mf` apart (see [`made_by_freecad`]).

use std::{
    fs,
    io::Read,
    path::Path,
    process::Command,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;

use super::solidcraft::{exec_arguments, run_command_within};

/// The FreeCAD command line tool when the project settings name none.
pub const DEFAULT_FREECAD_CLI: &str = "flatpak run --command=FreeCADCmd org.freecad.FreeCAD";

/// Mesh fineness: chord deviation in mm and angle in radians.
const LINEAR_DEFLECTION: f64 = 0.05;
const ANGULAR_DEFLECTION: f64 = 0.3;

/// The configured FreeCAD command, or [`DEFAULT_FREECAD_CLI`].
pub fn cli_command(configured: &str) -> &str {
    match configured.trim() {
        "" => DEFAULT_FREECAD_CLI,
        command => command,
    }
}

/// The STEP geometry of a SolidCraft model that is one imported STEP body and nothing else
/// (assemblies, modelled or edited parts are refused: FreeCAD would show other geometry).
pub fn imported_step_body(model: &Path) -> Result<Vec<u8>> {
    let file = fs::File::open(model).with_context(|| format!("opening {}", model.display()))?;
    let mut archive = zip::ZipArchive::new(file).with_context(|| format!("reading {}", model.display()))?;
    let mut document = String::new();
    archive
        .by_name("document.json")
        .context("the model has no document.json")?
        .read_to_string(&mut document)?;
    let document: Value = serde_json::from_str(&document).context("reading document.json")?;
    let features: Vec<&Value> = document["features"]
        .as_array()
        .map(|features| features.iter().filter(|feature| feature["suppressed"] != Value::Bool(true)).collect())
        .unwrap_or_default();
    let [feature] = features.as_slice() else {
        bail!("the model is not a single imported STEP body ({} features)", features.len());
    };
    ensure!(
        feature["type"] == "import",
        "the model is not a single imported STEP body (its feature is {})",
        feature["type"]
    );
    let blob = feature["step_blob"]
        .as_str()
        .filter(|blob| !blob.is_empty())
        .context("the imported body keeps no STEP geometry in the model")?;
    let mut step = Vec::new();
    archive
        .by_name(blob)
        .with_context(|| format!("the model has no {blob}"))?
        .read_to_end(&mut step)?;
    Ok(step)
}

/// Writes the mesh of a SolidCraft model's imported STEP body to `model_3mf` with FreeCAD.
pub fn mesh_imported_model(cli: &str, model: &Path, model_3mf: &Path, timeout: Duration) -> Result<()> {
    let step = imported_step_body(model)?;
    let work = tempfile::Builder::new().prefix("edm-freecad-").tempdir()?;
    let step_path = work.path().join("body.step");
    fs::write(&step_path, step)?;
    step_to_3mf(cli, &step_path, work.path(), model_3mf, timeout)
}

/// Meshes a STEP file into a 3MF with FreeCAD; `work` holds the script and the output first.
fn step_to_3mf(cli: &str, step: &Path, work: &Path, model_3mf: &Path, timeout: Duration) -> Result<()> {
    let output = work.join("model.3mf");
    let script = work.join("mesh.py");
    let quote = |path: &Path| serde_json::to_string(&path.to_string_lossy()).unwrap_or_default();
    fs::write(
        &script,
        format!(
            "import sys, Part, MeshPart\n\
             shape = Part.Shape()\n\
             shape.read({step})\n\
             if shape.isNull() or not shape.Faces:\n    \
                 sys.stderr.write('no geometry in the STEP file\\n')\n    \
                 sys.exit(1)\n\
             mesh = MeshPart.meshFromShape(Shape=shape, LinearDeflection={LINEAR_DEFLECTION}, AngularDeflection={ANGULAR_DEFLECTION})\n\
             mesh.write({output})\n",
            step = quote(step),
            output = quote(&output),
        ),
    )?;
    let command = command_for(cli, work, &script)?;
    run_command_within(command, &format!("FreeCAD ({cli}); set the FreeCAD command in the project settings"), "FreeCAD", "3MF export", timeout)?;
    ensure!(
        output.metadata().map(|metadata| metadata.len() > 0).unwrap_or(false),
        "FreeCAD wrote no 3MF"
    );
    if let Some(parent) = model_3mf.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(&output, model_3mf).with_context(|| format!("writing {}", model_3mf.display()))?;
    Ok(())
}

/// The FreeCAD command running `script`; a flatpak gets access to the `work` folder.
fn command_for(cli: &str, work: &Path, script: &Path) -> Result<Command> {
    let mut arguments = exec_arguments(cli);
    ensure!(!arguments.is_empty(), "the FreeCAD command is empty");
    if arguments.len() >= 2 && arguments[0].ends_with("flatpak") && arguments[1] == "run" {
        arguments.insert(2, format!("--filesystem={}", work.display()));
    }
    let mut command = Command::new(&arguments[0]);
    command.args(&arguments[1..]).arg(script).current_dir(work);
    Ok(command)
}

/// Whether a 3MF was written by FreeCAD (its model names `FreeCAD` as the application).
pub fn made_by_freecad(path: impl AsRef<Path>) -> bool {
    super::threemf::application(path).is_some_and(|application| application.starts_with("FreeCAD"))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::{io::Write, os::unix::fs::PermissionsExt, path::PathBuf};

    use super::*;

    pub(crate) fn sc_with(features: &str, blobs: &[(&str, &str)]) -> Vec<u8> {
        let mut bytes = std::io::Cursor::new(Vec::new());
        let mut zip = zip::ZipWriter::new(&mut bytes);
        let options = zip::write::SimpleFileOptions::default();
        for (name, content) in blobs {
            zip.start_file(*name, options).unwrap();
            zip.write_all(content.as_bytes()).unwrap();
        }
        zip.start_file("document.json", options).unwrap();
        zip.write_all(format!(r#"{{"features":{features}}}"#).as_bytes()).unwrap();
        zip.finish().unwrap();
        bytes.into_inner()
    }

    #[test]
    fn only_a_single_imported_body_is_meshed_by_freecad() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let model = temp.path().join("model.sc");
        let import = r#"{"type":"import","step_blob":"blobs/a.step","suppressed":false}"#;
        fs::write(&model, sc_with(&format!("[{import}]"), &[("blobs/a.step", "ISO-10303-21;")]))?;
        assert_eq!(imported_step_body(&model)?, b"ISO-10303-21;");
        let suppressed = r#"{"type":"cylinder","suppressed":true}"#;
        fs::write(&model, sc_with(&format!("[{import},{suppressed}]"), &[("blobs/a.step", "S")]))?;
        assert_eq!(imported_step_body(&model)?, b"S");
        fs::write(&model, sc_with(r#"[{"type":"cylinder"}]"#, &[]))?;
        assert!(imported_step_body(&model).is_err(), "modelled parts are refused");
        fs::write(&model, sc_with(&format!("[{import},{import}]"), &[("blobs/a.step", "S")]))?;
        assert!(imported_step_body(&model).is_err(), "several bodies are refused");
        fs::write(&model, sc_with(&format!(r#"[{import},{{"type":"fillet"}}]"#), &[("blobs/a.step", "S")]))?;
        assert!(imported_step_body(&model).is_err(), "edited imports are refused");
        Ok(())
    }

    #[test]
    fn a_fake_freecad_writes_the_3mf_and_is_recognised() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let model = temp.path().join("model.sc");
        fs::write(
            &model,
            sc_with(r#"[{"type":"import","step_blob":"blobs/a.step"}]"#, &[("blobs/a.step", "ISO-10303-21;")]),
        )?;
        let cli = write_fake_freecad(temp.path(), "FreeCAD")?;
        let model_3mf = temp.path().join("out").join("model.3mf");
        mesh_imported_model(cli.to_str().unwrap(), &model, &model_3mf, Duration::from_secs(20))?;
        assert!(made_by_freecad(&model_3mf));
        let other = temp.path().join("other.3mf");
        fs::write(&other, fake_3mf("SolidCraft"))?;
        assert!(!made_by_freecad(&other));
        assert!(!made_by_freecad(temp.path().join("missing.3mf")));
        let missing = mesh_imported_model("/nonexistent/FreeCADCmd", &model, &model_3mf, Duration::from_secs(5));
        assert!(format!("{:#}", missing.unwrap_err()).contains("set the FreeCAD command"));
        Ok(())
    }

    #[test]
    fn flatpak_freecad_gets_access_to_the_work_folder() -> Result<()> {
        let command = command_for(DEFAULT_FREECAD_CLI, Path::new("/tmp/w"), Path::new("/tmp/w/mesh.py"))?;
        let arguments: Vec<_> = command.get_args().map(|argument| argument.to_string_lossy().into_owned()).collect();
        assert_eq!(command.get_program(), "flatpak");
        assert_eq!(
            arguments,
            ["run", "--filesystem=/tmp/w", "--command=FreeCADCmd", "org.freecad.FreeCAD", "/tmp/w/mesh.py"]
        );
        assert_eq!(cli_command("  "), DEFAULT_FREECAD_CLI);
        assert_eq!(cli_command(" /opt/FreeCADCmd "), "/opt/FreeCADCmd");
        Ok(())
    }

    pub(crate) fn fake_3mf(application: &str) -> Vec<u8> {
        let mut bytes = std::io::Cursor::new(Vec::new());
        let mut zip = zip::ZipWriter::new(&mut bytes);
        zip.start_file("3D/3dmodel.model", zip::write::SimpleFileOptions::default()).unwrap();
        write!(
            zip,
            "<?xml version=\"1.0\"?>\n<model unit=\"millimeter\">\n <metadata name=\"Application\">{application}</metadata>\n <resources/>\n</model>\n"
        )
        .unwrap();
        zip.finish().unwrap();
        bytes.into_inner()
    }

    /// A `FreeCADCmd` stand-in: copies a prepared 3MF to the path in the script's `mesh.write`.
    pub(crate) fn write_fake_freecad(directory: &Path, application: &str) -> Result<PathBuf> {
        let prepared = directory.join(format!("fake-{application}.3mf"));
        fs::write(&prepared, fake_3mf(application))?;
        let cli = directory.join("FreeCADCmd");
        fs::write(
            &cli,
            format!(
                "#!/bin/sh\nout=$(sed -n 's/^mesh.write(\"\\(.*\\)\")$/\\1/p' \"$1\")\ncp '{}' \"$out\"\n",
                prepared.display()
            ),
        )?;
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o755))?;
        Ok(cli)
    }
}
