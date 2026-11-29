# Rust EDM

![Rust EDM](docs/images/banner.svg)

Rust EDM keeps the parts, assemblies, drawings and manufacturing files of a [SolidCraft](https://github.com/tangency-labs/solidcraft) project. Each part has revisions. A released revision is read-only. You check a design out into a workspace, edit it in SolidCraft, and check it back in.

The project is a folder of files. Metadata is TOML next to the CAD files, so the folder can be copied, backed up, or kept in git.

You need SolidCraft, both the desktop app and `solidcraft-cli`. Everything else is optional:

- **FreeCAD** (the `org.freecad.FreeCAD` Flatpak) makes a part's `model.3mf` when SolidCraft's mesh export fails or times out.
- **PrusaSlicer** is used for the manufacturing round trip.
- **A GPG key** signs a release.

The walkthrough below uses `examples/RC10_ Secondary.step`. The screenshots further down are from the built-in telescope demo (`edm demo`).

## Walkthrough: a STEP file to a released assembly

![ISO preview of the RC10 secondary mirror assembly, imported from examples/RC10_ Secondary.step](docs/images/rc10-secondary.png)

`RC10_ Secondary.step` is the secondary mirror unit of a 10" RC telescope, exported from Fusion 360 as AP214. It holds **one product with ten solid bodies** and no assembly structure. Rust EDM splits such a multi-body part into a sub-assembly with one part per body. The commands assume `edm` is installed (`cargo install --path edm-cli`, or a link named `edm` to `rust-edm`); otherwise use `rust-edm edm`, `cargo run --bin edm --` or the AppImage with `edm` as its first argument (see [Run it](#run-it)).

```console
$ edm init Mirror --name "RC10 Mirror" --prefix RC --digits 4
$ edm import-step Mirror "examples/RC10_ Secondary.step" --dry-run
10 Zoll RC Secondary ×1 (assembly)
  SecondaryMirror ×1 (part)
  Mirrorholder ×1 (part)
  Spider ×1 (part)
  Vane1 ×1 (part)
  ...
  Attach4 ×1 (part)
10 part(s) and 1 assembly(ies)

$ edm import-step Mirror "examples/RC10_ Secondary.step"
[3/11] SecondaryMirror, Mirrorholder, Vane3, Vane4, Attach2, Attach3
...
Created RC-0001 SecondaryMirror
...
Created RC-0011 10 Zoll RC Secondary
Top level: RC-0011
```

The import runs several SolidCraft jobs at once. On a desktop CPU it takes about 7 s, against about 20 s one body after another. Each body part gets `model.sc`, `iso.png`, `model.3mf` and its own original geometry as `model.step`:

```console
$ edm show Mirror RC-0001
RC-0001 — SecondaryMirror (Part)
Body of 10 Zoll RC Secondary (imported from RC10_ Secondary.step)
  A.1 InWork  4 file(s)  Initial revision
    model.step  STEP AP214 (AUTOMOTIVE_DESIGN)
```

Keep the original file as a project document, so you can import it again once the import filters improve:

```console
$ edm doc add Mirror source "examples/RC10_ Secondary.step"
Added RC10_ Secondary.step to Source
```

Check out, edit in SolidCraft, check in. The parts have not been released yet, so check-in overwrites `A.1`. The workspace is empty afterwards, apart from its `.edm/` folder:

```console
$ edm checkout Mirror RC-0011 ws
Checked out 11 part(s) into ws
$ edm status ws
Workspace is clean
$ edm checkin Mirror ws
Checked in RC-0001 A.1
...
Removed from the workspace: RC-0011, RC-0001, ..., RC-0010
```

Release the whole tree and verify it:

```console
$ edm release Mirror RC-0011 A.1 --with-children
Released RC-0011 A.1
Release form: Mirror/parts/RC-0011/A.1/release-form.pdf
Manifest:     Mirror/parts/RC-0011/A.1/release-manifest.toml
Signature:    Not signed (no GPG key set for the project)
$ edm verify Mirror RC-0011 A.1
RC-0011 A.1: 43 files of 11 revisions match the release manifest; not signed
```

All of this is also in the window. **Import STEP** is on the Design tab, **Add** under Source is on the Project tab, and **Check out**, **Check in** and **Release** are on Design.

## Check out, edit, check in

![Check out copies a revision into a flat workspace, SolidCraft edits that copy, and check in stores the next iteration](docs/images/cycle.svg)

Check-out copies the part and every part it uses into one flat folder, and locks each of them. Inside the models, links are rewritten from revision paths such as `../../TEL-0001/A.1/model.sc` to flat workspace names such as `TEL-0001_tube.sc`. That is the file SolidCraft opens.

Check-in hashes every file. A changed part is stored (see [Revisions](#revisions)), and a new `.sc` file in the workspace becomes a new part. Assemblies that still point at the older revision are brought up to date, with their links and previews, so the tree you are working on stays consistent. A released revision is never rewritten. "Latest released" keeps the tree you released.

After a successful check-in, the parts are unlocked and their files are removed from the workspace, so it can't hold outdated copies. Files that Rust EDM doesn't track stay there and are listed. **Wipe workspace** (Design tab, `edm wipe-workspace`) empties a workspace before a check-out. It first lists changes that were never checked in and asks before it discards them. Close SolidCraft before either one.

`solidcraft-cli` writes `iso.png` and `model.3mf` beside the model when a part is created or checked in. Each preview step stops after 2 minutes (`EDM_PREVIEW_TIMEOUT`). If SolidCraft's 3MF export fails, times out or leaves out a body, there are two fallbacks:

- **A part imported from STEP:** FreeCAD meshes its STEP body. The Files tab marks the file "made with FreeCAD".
- **An assembly:** the assembly's 3MF is built from its parts' meshes, placed as in the assembly. The Files tab marks it "assembled from part meshes".

If the CLI is missing, the part is still stored and the preview is skipped.

## Revisions

![A.1 in work, check in overwrites A.1, release, then revise to B.1. Roll back and files added after release leave the released files unchanged](docs/images/revisions.svg)

`A.1` is the first save. Until the part's first release, check-ins, assembly updates and roll backs overwrite `A.1` in place. The history log still records each one. If a saved baseline names `A.1`, it stays frozen and the check-in makes `A.2` instead. Release freezes the revision: the files are made read-only, and the revision you released gains a manifest and a PDF release form. Revise starts the next letter, `B.1`, as a new in-work copy, and check-ins after that make `B.2`, `B.3`, and so on.

Because there are no old iterations before a release, a sub-assembly you removed from an unreleased assembly can be deleted. Deleting an assembly can also delete the parts it contains (`--with-contents`). Parts that another assembly uses or a baseline names are kept.

An assembly can be released when every part under it is released. The Release button can release that whole tree in one step. A checked-out or obsolete part blocks the release.

Roll back copies an older revision forward as a new in-work revision. If `C.1` is the one you want back, and the latest released revision is `E`, the new revision is `F.1`. `C.1` stays as it was. Assemblies above follow, the same way they do after a revise.

## The window

The ribbon has five tabs: **Project**, **Design**, **Make**, **Build**, and **View**. The window follows the system theme.

### Project

![Project tab: specification, technical documents and analysis reports, plus the workspace and the configuration](docs/images/project.png)

The Project tab holds documents that belong to the job rather than to one part: Specification, Technical documents, Analysis reports, and Source. Source is for the original `.step`, `.3fz` or other CAD files, kept for a later re-import. Documents have no revisions and no release. Replacing a document keeps the previous file. Each category and each document has an **Open folder** button, for files that no app on your system opens.

This tab is also where you choose the workspace folder, see whether it is clean, and save a baseline; Check out, Check in and Wipe workspace are on the Design tab. A baseline freezes which revision each part in the workspace was on, under a name you choose. The configuration control (Latest, Latest released, a named release, or a baseline) is on this tab and again above the parts list. The structure, the bill of materials and the viewer all follow it.

### Design

![Design tab: the telescope structure, released revisions, and the bill of materials](docs/images/design.png)

Design is the engineering side. The structure lists each assembly with the parts it uses, parts before sub-assemblies, and a quantity when a part is used more than once. A green mark means that revision is released. A small factory mark means the part has manufacturing data.

The same part opens onto Info, Files, History, BOM, Where used, and Viewer. The bill of materials is the indented tree with quantity at each level and total quantity. Export CSV writes that table. Where used lists every assembly that uses the part, in this project and in other projects this machine has opened.

From here you create a part, build an assembly from parts already in the project, import a STEP file, add a drawing, revise, roll back, release, and open the model in SolidCraft. Opening a part that is not checked out offers a check-out, or a read-only view that cannot be checked in.

### The model

![ISO preview of the telescope assembly, generated when the revision was stored](docs/images/viewer.png)

The Viewer shows the ISO picture SolidCraft rendered, or an interactive view of `model.3mf`. Drag to orbit, scroll to zoom, and double-click to reset. The same commands are on the View tab, together with the release form and Verify.

The interactive view is a preview of the exported mesh, drawn on the CPU. A large assembly is slower to rotate than a single part.

### A release

![Release form for telescope assembly A.1, with the picture, the manifest hash, and the released structure](docs/images/release-form.png)

Releasing a revision writes three things into that revision's folder:

- `release-manifest.toml`, listing every file in the tree with its SHA-256, and the parts list
- `release-manifest.toml.asc`, a detached GPG signature, when a key is set in Settings
- `release-form.pdf`, with the picture, the structure, the history and the signature

Verify reads the files back against the manifest and checks the signature. The form in the picture says "Not signed" because that demo project has no GPG key. The release still stands. With a key set, the form names the signature and Verify checks it. Anything added after the release is reported as information. It does not change the signed files.

### Make

![Make tab: the bolt's engineering files above, and manufacturing revision M1.1 with a G-code file and an order line below](docs/images/make.png)

Make is manufacturing and purchasing, and it starts from an engineering release. Print files (STL, 3MF, G-code) and order lines (a standard, a supplier, an order number) are stored beside the engineering revision, in `mfg/`, and they do not change it.

Open in PrusaSlicer checks the manufacturing 3MF, or the engineering `model.3mf` when there is no manufacturing 3MF yet, out to a work folder and opens it. The default command is `flatpak run com.prusa3d.PrusaSlicer`. Check-in stores new or changed `.3mf`, `.gcode`, `.bgcode` and `.stl` files as the next manufacturing iteration: `M1.1`, then `M1.2`. After a manufacturing release, the next revision is `M2.1`.

A manufacturing revision can be released only while its engineering revision is still released. It gets its own manifest, optional signature and PDF form. Parts in an assembly that have no manufacturing release are listed as a warning. A bought part often needs none.

### Added after a release

![The tube's released files, and a coating report marked as added after the release](docs/images/addendum.png)

A test report or a signed drawing can arrive after the release. Add after release stores it next to that revision and marks it. The released model, the manifest and the signature stay as they were. The same action exists for a released manufacturing revision.

### Build

![Build tab: drilling fixture TEL-B0001, with no release, edited in place](docs/images/build.png)

Build is for the things that help you make the part: drilling fixtures, protective plates, holding devices. They live in `build/` inside the project and are numbered from the project prefix, such as `TEL-B0001`. They have no release and no manufacturing data. You edit the model in place, in SolidCraft, and regenerate the preview after saving. STEP import, the Structure/List views and delete with contents work here too. **Move to Build** on the Design tab moves an existing part here.

## On disk

```text
Telescope/
  edm-project.toml                 # name, part-number prefix, tool paths
  parts/
    TEL-0001/                      # telescope tube
      part.toml
      A.1/
        rev.toml                   # revision, state, hashes, parts list
        model.sc                   # always this name inside the project
        model.3mf
        iso.png
        model.step                 # original STEP body, when imported
      addenda/A.1/                 # files added after the release
    TEL-0006/                      # bolt
      mfg/M1.1/                    # manufacturing revision
    TEL-0008/                      # telescope assembly
      A.1/
        release-manifest.toml      # written for the revision you release
        release-form.pdf
  baselines/
  docs/
    specification/
    technical-documents/
    analysis-reports/
    source/                        # original STEP / 3FZ files
  build/                           # fixtures and other build items
  deleted/                         # removed parts, numbers never reused

workspace/                         # a separate folder, one per checkout
  .edm/workspace.toml
  TEL-0001_tube.sc                 # flat name SolidCraft opens
  TEL-0008_telescope_assembly.sc
```

The tube is shown in full. Every other part has the same `part.toml` and `A.1/model.sc`; the bolt and assembly lines above are the extra folders from the pictures. The model in the project is always `model.sc`. In the workspace it uses the part's file name, `TEL-0001_tube.sc`. Drawings keep their own names and are prefixed with that file name in the workspace.

Deleted parts move to `deleted/`. Their numbers are not used again.

## Which revision you are looking at

The configuration chooses the revision behind the structure, the bill of materials and the viewer:

- **Latest** is the newest revision that is not obsolete.
- **Latest released** is the newest released revision.
- **A named release**, such as "Telescope assembly, Release A", is the tree that assembly linked to when that revision was released. Later work does not change it, so you can switch back to it.
- **A baseline** is a set of revisions you froze from a workspace.

## Parts from another project

A released part or assembly from another Rust EDM project can be used in this one. The released tree is copied in, under the same part numbers, and the other project remains the owner. You can switch which of its releases this project uses. Assemblies here follow that switch. The release state follows the source project: if the part is made obsolete there, it shows up obsolete here.

## Importing a STEP assembly

Import STEP reads the assembly structure and creates a part for each distinct component and an assembly for each sub-assembly, placed as in the file. Repeated copies of the same part, including a mirrored copy of a symmetric part such as a screw, become one part with a quantity. You can import a single sub-assembly instead of the whole file. The import needs `solidcraft-cli`, because each body is brought in through SolidCraft.

- **Multi-body parts** (common in Fusion 360 exports, such as the examples in `examples/`) become a sub-assembly with one part per body, named after the body. Turn this off with the import window's checkbox or `--no-split`.
- **The original geometry** of each body is kept as `model.step`. The Files tab shows its version (AP203, AP214, AP242).
- **Parallel jobs:** parts are made side by side, then assemblies level by level. The default is the number of CPU cores, at most 6. Change it in Settings ("STEP import jobs"), with `edm settings --import-jobs N` or with `EDM_IMPORT_JOBS`. `1` imports one part after another.
- **Failures:** if one part fails, nothing is stored and no part numbers are used up.

## Run it

There is one program, `rust-edm`. Started normally it opens the window. It runs the `edm` command line instead when its first argument is `edm`, or when it is started under the name `edm` (for example through a link).

```bash
cargo run                                        # the window
EDM_PROJECT=~/edm/Telescope cargo run            # the window, with a project open
cargo run -- edm list ~/edm/Telescope            # the command line, through rust-edm
cargo run --bin edm -- list ~/edm/Telescope      # the same, through the stand-alone edm
```

To create the demo project:

```bash
cargo run --bin edm -- init ~/edm/Telescope --name Telescope --prefix TEL --digits 4
cargo run --bin edm -- demo ~/edm/Telescope
```

`init` creates an empty project. `demo` fills it with the telescope used in the pictures above, and it needs `solidcraft-cli` on `PATH` (or pass `--solidcraft` to `init`). Part numbers in that demo are `TEL-0001` through `TEL-0008`.

### Install

```bash
cargo install --path .          # rust-edm: the window, and `rust-edm edm …`
cargo install --path edm-cli    # edm: the command line on its own (optional)
```

Instead of installing `edm`, a link works too: `ln -s "$(which rust-edm)" ~/.local/bin/edm`.

### AppImage

A single AppImage holds both the window and the command line:

```bash
scripts/appimage.sh             # target/appimage/rust-edm-0.1.0-x86_64.AppImage
./rust-edm-0.1.0-x86_64.AppImage                              # the window
./rust-edm-0.1.0-x86_64.AppImage edm list ~/edm/Telescope     # the command line
ln -s rust-edm-0.1.0-x86_64.AppImage edm && ./edm list ~/edm/Telescope
```

`scripts/appimage.sh` runs `cargo appimage` and renames `target/appimage/rust-edm.AppImage` to `rust-edm-<version>-<arch>.AppImage`, taking the version from `Cargo.toml`. Extra arguments go on to `cargo appimage`. Both need `cargo install cargo-appimage` and `appimagetool`. Relative project paths work from the folder you start the AppImage in.

### Settings and examples

Settings, in the Project tab, store your name for the history and the release forms, the GPG key, the commands used to launch SolidCraft, PrusaSlicer and FreeCAD, the FreeCAD fallback switch, and the number of STEP import jobs. An empty SolidCraft app command finds the installed SolidCraft each time, so updates are picked up. An empty PrusaSlicer command means `flatpak run com.prusa3d.PrusaSlicer`, and an empty FreeCAD command means `flatpak run --command=FreeCADCmd org.freecad.FreeCAD`.

The `examples/` folder holds STEP files for trying the import: `RC10_ Secondary.step`, `Blendrohr.step` and `Basisplatte_Fuellung.step` are multi-body parts, and `Spiegelhalter_Spiegel_Assy.step` is an assembly.

### Code layout

- `src/main.rs`: the `rust-edm` program. It decides between the window (`src/gui/`) and the command line.
- `src/cli.rs`: the `edm` command line, part of the library.
- `src/core/`: projects, revisions, workspaces, STEP import, releases.
- `edm-cli/`: a small package that only builds the stand-alone `edm`. It is separate so that `cargo appimage` makes one AppImage, not two.

## Command line

`edm --help` lists every command. With only the AppImage, use `./rust-edm-0.1.0-x86_64.AppImage edm --help`, or a link named `edm` to it (see [AppImage](#appimage)). `rust-edm --help` without `edm` would just open the window. The ones that follow the pictures:

| Command | What it does |
| --- | --- |
| `init` | Create a project folder |
| `demo` | Build the telescope demo |
| `list` | Parts, with the revision a configuration selects |
| `show` | One part: revisions, files, bill of materials |
| `checkout` / `checkin` | Workspace round trip; check-in empties the workspace |
| `status` | What changed in a workspace |
| `wipe-workspace --yes` | Empty a workspace; without `--yes` it only lists what would go |
| `delete --with-contents` | Delete a part, or an assembly with the parts only it uses |
| `release --with-children` | Release a part, or a whole assembly tree |
| `revise` | Start the next letter |
| `roll-back` | Copy an older revision forward |
| `import-step` | Import a STEP assembly, or one sub-assembly (`--dry-run`, `--no-split`) |
| `preview` | Make the 3MF and ISO PNG again |
| `use-from` / `use-release` | Use a part owned by another project |
| `where-used` | Assemblies that use a part |
| `mfg-new`, `mfg-add`, `mfg-release` | Manufacturing files and their release |
| `mfg-checkout` / `mfg-checkin` | PrusaSlicer work folder |
| `doc` | Project documents: `list`, `add`, `replace`, `delete`, `path` |
| `build` | Fixtures and other build items |
| `move-to-build` | Move a Design part into Build |
| `settings` | Tool commands, GPG key, FreeCAD fallback, import jobs |
| `verify` | Check a release against its manifest and signature |

Paths and flags are in `edm <command> --help` (`<AppImage> edm <command> --help` with the AppImage). The project folder is the first argument of almost every command.

## Limits

- One person at a time. Each part has a single lock.
- The 3D view draws the exported mesh on the CPU. It is a preview.
- Standard parts are ordinary parts. There is no separate fastener library.
- Git is left to you. The folder is plain files, and large `.sc` and `.3mf` files are easier to version with Git LFS.
- STEP import reads the usual assembly structure (AP203, AP214 and AP242). A mirrored placement is put at the origin, with a warning. A mirrored copy of a symmetric part is merged with the original. Identical bodies of a multi-body part are not merged yet.
- The FreeCAD fallback only covers parts that are one imported STEP body. FreeCAD is not a full CAD alternative to SolidCraft here.
- Before the first release, overwritten iterations are gone. Save a baseline to freeze a pre-release state.

## License

Rust EDM is released under the [MIT License](LICENSE).

The ribbon icons are [Tabler Icons](https://github.com/tabler/tabler-icons), MIT, recoloured. See `assets/icons/LICENSE`. The STEP files in `examples/` are sample models for trying the import.
