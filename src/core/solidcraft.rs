use std::{fs, path::Path, process::Command};

use anyhow::{Context, Result, ensure};

pub fn generate_previews(
    cli: impl AsRef<Path>,
    model: impl AsRef<Path>,
    output_dir: impl AsRef<Path>,
) -> Result<()> {
    let output_dir = output_dir.as_ref();
    generate_previews_to(
        cli,
        model,
        output_dir.join("model.3mf"),
        output_dir.join("iso.png"),
    )
}

pub fn generate_previews_to(
    cli: impl AsRef<Path>,
    model: impl AsRef<Path>,
    model_3mf: impl AsRef<Path>,
    iso_png: impl AsRef<Path>,
) -> Result<()> {
    let cli = cli.as_ref();
    let model = model.as_ref();
    let model_3mf = model_3mf.as_ref();
    let iso_png = iso_png.as_ref();
    run(
        cli,
        &[
            "run",
            "--in",
            path_arg(model)?,
            "--out",
            path_arg(&model_3mf)?,
        ],
    )?;
    run(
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
    )?;
    Ok(())
}

pub fn run(cli: &Path, arguments: &[&str]) -> Result<()> {
    let output = Command::new(cli)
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
