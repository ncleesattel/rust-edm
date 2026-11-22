# Rust EDM

![Rust EDM](docs/images/banner.svg)

Rust EDM keeps the parts, assemblies, drawings and manufacturing files of a [SolidCraft](https://github.com/tangency-labs/solidcraft) project. Each part has revisions. A released revision is read-only. You check a design out into a workspace, edit it in SolidCraft, and check it back in.

The project is a folder of files. Metadata is TOML next to the CAD files, so the folder can be copied, backed up, or kept in git.

You need SolidCraft, both the desktop app and `solidcraft-cli`. PrusaSlicer is optional and is used for the manufacturing round trip. A GPG key is optional and is used to sign a release.

The pictures below are the built-in telescope demo (`edm demo`).

## Check out, edit, check in

![Check out copies a revision into a flat workspace, SolidCraft edits that copy, and check in stores the next iteration](docs/images/cycle.svg)

Check-out copies the part and every part it uses into one flat folder, and locks each of them. Inside the models, links are rewritten from revision paths such as `../../TEL-0001/A.1/model.sc` to flat workspace names such as `TEL-0001_tube.sc`. That is the file SolidCraft opens.

Check-in hashes every file. An unchanged part is unlocked and left where it is. A changed part is stored as the next iteration, so `A.1` becomes `A.2`. A new `.sc` file in the workspace becomes a new part. Assemblies that still point at the older revision get a new revision as well, with their links and previews brought up to date, so the tree you are working on stays consistent. A released revision is never rewritten. "Latest released" keeps the tree you released.

`solidcraft-cli` writes `iso.png` and `model.3mf` beside the model when a part is created or checked in. If the CLI is missing, the part is still stored and the preview is skipped.

## Revisions

![A.1 in work, check in to A.2, release, then revise to B.1. Roll back and files added after release leave the released files unchanged](docs/images/revisions.svg)

`A.1` is the first save. Further check-ins while that revision is in work become `A.2`, `A.3`, and so on. Release freezes the revision: the files are made read-only, and the revision you released gains a manifest and a PDF release form. Revise starts the next letter, `B.1`, as a new in-work copy.

An assembly can be released when every part under it is released. The Release button can release that whole tree in one step. A checked-out or obsolete part blocks the release.

Roll back copies an older revision forward as a new in-work revision. If `C.1` is the one you want back, and the latest released revision is `E`, the new revision is `F.1`. `C.1` stays as it was. Assemblies above follow, the same way they do after a revise.

## The window

The ribbon has five tabs: **Project**, **Design**, **Make**, **Build**, and **View**. The window follows the system theme.

### Project

![Project tab: specification, technical documents and analysis reports, plus the workspace and the configuration](docs/images/project.png)

The Project tab holds documents that belong to the job rather than to one part: Specification, Technical documents, and Analysis reports. They have no revisions and no release. Replacing a document keeps the previous file.

This tab is also where you choose the workspace folder, see whether it is clean, check the workspace in, and save a baseline. A baseline freezes which revision each part in the workspace was on, under a name you choose. The configuration control (Latest, Latest released, a named release, or a baseline) is on this tab and again above the parts list. The structure, the bill of materials and the viewer all follow it.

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

Build is for the things that help you make the part: drilling fixtures, protective plates, holding devices. They live in `build/` inside the project and are numbered from the project prefix, such as `TEL-B0001`. They have no release and no manufacturing data. You edit the model in place, in SolidCraft, and regenerate the preview after saving. STEP import works here too.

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

## Run it

```bash
cargo run
```

That opens the window. To open a project immediately:

```bash
EDM_PROJECT=~/edm/Telescope cargo run
```

The command-line tool is the `edm` binary:

```bash
cargo run --bin edm -- init ~/edm/Telescope --name Telescope --prefix TEL --digits 4
cargo run --bin edm -- demo ~/edm/Telescope
```

`init` creates an empty project. `demo` fills it with the telescope used in the pictures above, and it needs `solidcraft-cli` on `PATH` (or pass `--solidcraft` to `init`). Part numbers in that demo are `TEL-0001` through `TEL-0008`.

Settings, in the Project tab, store your name for the history and the release forms, the GPG key, and the commands used to launch SolidCraft and PrusaSlicer. An empty PrusaSlicer command means the Flatpak command above.

## Command line

`edm --help` lists every command. The ones that follow the pictures:

| Command | What it does |
| --- | --- |
| `init` | Create a project folder |
| `demo` | Build the telescope demo |
| `list` | Parts, with the revision a configuration selects |
| `show` | One part: revisions, files, bill of materials |
| `checkout` / `checkin` | Workspace round trip |
| `status` | What changed in a workspace |
| `release --with-children` | Release a part, or a whole assembly tree |
| `revise` | Start the next letter |
| `roll-back` | Copy an older revision forward |
| `import-step` | Import a STEP assembly, or one sub-assembly |
| `use-from` / `use-release` | Use a part owned by another project |
| `where-used` | Assemblies that use a part |
| `mfg-new`, `mfg-add`, `mfg-release` | Manufacturing files and their release |
| `mfg-checkout` / `mfg-checkin` | PrusaSlicer work folder |
| `doc` | Project documents |
| `build` | Fixtures and other build items |
| `verify` | Check a release against its manifest and signature |

Paths and flags are in `edm <command> --help`. The project folder is the first argument of almost every command.

## Limits

- One person at a time. Each part has a single lock.
- The 3D view draws the exported mesh on the CPU. It is a preview.
- Standard parts are ordinary parts. There is no separate fastener library.
- Git is left to you. The folder is plain files, and large `.sc` and `.3mf` files are easier to version with Git LFS.
- STEP import reads the usual assembly structure (AP203, AP214 and AP242). A mirrored placement is put at the origin, with a warning. A mirrored copy of a symmetric part is merged with the original.

## Icons

The ribbon icons are [Tabler Icons](https://github.com/tabler/tabler-icons), MIT, recoloured. See `assets/icons/LICENSE`.
