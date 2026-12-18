//! A `FrontX` frontend: the shell's workspace with the product's micro-frontends
//! mounted under `src-app/mfe_packages/`. JSON is read and package.json pins
//! are rewritten; JavaScript is never run.
//!
//! What it checks is what assembling one by hand showed going wrong: the
//! shell is a `FrontX` workspace that builds its micro-frontends and the
//! manifests it reads; each micro-frontend declares where it mounts
//! (`mfe.json`); and a micro-frontend gets the `FrontX` packages the shell
//! carries, whatever versions it pinned. Those pins are set to the shell's and
//! recorded in `frontend/frontx.lock.json`, so a build that then fails on a
//! name the shell's version lacks is explained by the lock, not discovered in
//! a stack trace.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use gearbox_ir::{FileEntry, RelPath};
use serde_json::{Value, json};

use super::{GenerateError, GenerateInput};

fn invalid(message: impl Into<String>) -> GenerateError {
    GenerateError::Ui(message.into())
}

/// The npm scope whose packages a `FrontX` shell carries for its micro-frontends.
const FRONTX_SCOPE: &str = "@gears-frontx/";

/// Build output at a package root. A directory with the same name inside
/// its sources may be part of the product.
const ROOT_BUILD_DIRS: &[&str] = &["dist", "dist-lib"];

/// Files at the shell's root that generation writes itself: a shell's own
/// (Studio's portal has a `Dockerfile`) gives way, and a product that wants
/// it overlays the `frontx/*` template instead.
const GENERATED: &[&str] = &[
    "Dockerfile",
    ".dockerignore",
    "nginx.conf",
    "frontx.lock.json",
];

/// An assembled workspace installs from its own npm lock, regardless of
/// which type its input packages used on their own.
const INPUT_NPM_LOCKS: &[&str] = &["package-lock.json", "npm-shrinkwrap.json"];

/// The workspace glob a `FrontX` shell mounts micro-frontends from.
const MFE_WORKSPACE: &str = "src-app/mfe_packages/*";

type PackageFiles = Vec<(String, Vec<u8>)>;

/// Copy the package's files in stable order. Prune private files, caches and
/// replaced paths before rejecting symlinks among the entries we would copy.
fn walk(dir: &Path, skip: impl Fn(&str) -> bool) -> Result<PackageFiles, GenerateError> {
    let mut files = Vec::new();
    for entry in walkdir::WalkDir::new(dir)
        .follow_links(false)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|entry| {
            if entry.depth() == 0 {
                return true;
            }
            let name = entry.file_name().to_string_lossy();
            !name.starts_with('.')
                && name != "node_modules"
                && !(entry.depth() == 1 && ROOT_BUILD_DIRS.contains(&name.as_ref()))
                && entry
                    .path()
                    .strip_prefix(dir)
                    .is_ok_and(|path| !skip(&path.to_string_lossy().replace('\\', "/")))
        })
    {
        let entry = entry.map_err(|e| invalid(e.to_string()))?;
        if entry.file_type().is_symlink() {
            return Err(invalid(format!(
                "{}: symlinks are not copied into a frontend",
                entry.path().display()
            )));
        }
        if entry.file_type().is_file() {
            let relative = entry
                .path()
                .strip_prefix(dir)
                .map_err(|e| invalid(e.to_string()))?;
            let relative = relative.to_str().ok_or_else(|| {
                invalid(format!("{}: filename is not UTF-8", entry.path().display()))
            })?;
            #[cfg(unix)]
            if relative.contains('\\') {
                return Err(invalid(format!(
                    "{}: filename contains a backslash",
                    entry.path().display()
                )));
            }
            let bytes = std::fs::read(entry.path())
                .map_err(|e| invalid(format!("{}: {e}", entry.path().display())))?;
            files.push((relative.replace('\\', "/"), bytes));
        }
    }
    Ok(files)
}

fn read_json(path: &Path) -> Result<Value, GenerateError> {
    let bytes = std::fs::read(path).map_err(|e| invalid(format!("{}: {e}", path.display())))?;
    serde_json::from_slice(&bytes).map_err(|e| invalid(format!("{}: {e}", path.display())))
}

fn str_field<'a>(manifest: &'a Value, key: &str, what: &str) -> Result<&'a str, GenerateError> {
    manifest[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| invalid(format!("{what}: package.json needs `{key}`")))
}

/// The `FrontX` packages a shell gives what it mounts, name to version: the ones
/// its own workspace carries under `packages/`, the `FrontX` it depends on, and
/// itself.
fn carried(shell_dir: &Path, manifest: &Value) -> Result<BTreeMap<String, String>, GenerateError> {
    let mut carries = BTreeMap::new();
    for section in ["dependencies", "devDependencies", "optionalDependencies"] {
        if let Some(deps) = manifest[section].as_object() {
            for (name, spec) in deps {
                // A range (`*`, `>=0.2.0-0`) says what the shell accepts, not
                // what it carries.
                if let Some(spec) = spec.as_str()
                    && name.starts_with(FRONTX_SCOPE)
                    && is_exact(spec)
                {
                    carries.insert(name.clone(), spec.to_owned());
                }
            }
        }
    }
    let packages = shell_dir.join("packages");
    if packages.is_dir() {
        let mut dirs: Vec<_> = std::fs::read_dir(&packages)
            .map_err(|e| invalid(format!("{}: {e}", packages.display())))?
            .filter_map(Result::ok)
            .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
            .filter(|e| e.path().join("package.json").is_file())
            .collect();
        dirs.sort_by_key(std::fs::DirEntry::file_name);
        for dir in dirs {
            let package = read_json(&dir.path().join("package.json"))?;
            if let (Some(name), Some(version)) =
                (package["name"].as_str(), package["version"].as_str())
            {
                carries.insert(name.to_owned(), version.to_owned());
            }
        }
    }
    if let (Some(name), Some(version)) = (manifest["name"].as_str(), manifest["version"].as_str()) {
        carries.insert(name.to_owned(), version.to_owned());
    }
    Ok(carries)
}

/// The shell's own micro-frontends: the directories under
/// `src-app/mfe_packages/` that hold an `mfe.json`.
fn own_mfes(shell_dir: &Path) -> Result<BTreeSet<String>, GenerateError> {
    let dir = shell_dir.join("src-app/mfe_packages");
    if !dir.is_dir() {
        return Ok(BTreeSet::new());
    }
    Ok(std::fs::read_dir(&dir)
        .map_err(|e| invalid(format!("{}: {e}", dir.display())))?
        .filter_map(Result::ok)
        .filter(|e| e.path().join("mfe.json").is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect())
}

/// An exact version, `0.2.0` or `0.2.0-alpha.16`: not a range, tag or link.
fn is_exact(spec: &str) -> bool {
    cargo_metadata::semver::Version::parse(spec.strip_prefix('v').unwrap_or(spec)).is_ok()
}

/// One pin of a micro-frontend set to the shell's.
struct Aligned {
    package: String,
    from: String,
    to: String,
}

/// Set every `FrontX` pin the shell carries to the shell's version; the rest is
/// left as written. Returns what changed.
fn align(manifest: &mut Value, carries: &BTreeMap<String, String>) -> Vec<Aligned> {
    let mut changed = Vec::new();
    for section in [
        "dependencies",
        "devDependencies",
        "optionalDependencies",
        "peerDependencies",
    ] {
        let Some(deps) = manifest.get_mut(section).and_then(Value::as_object_mut) else {
            continue;
        };
        for (name, spec) in deps.iter_mut() {
            let (Some(want), Some(have)) = (spec.as_str(), carries.get(name)) else {
                continue;
            };
            if want == have || !is_exact(want) || !is_exact(have) {
                continue;
            }
            changed.push(Aligned {
                package: name.clone(),
                from: want.to_owned(),
                to: have.clone(),
            });
            *spec = Value::String(have.clone());
        }
    }
    changed
}

/// The directory a source or the product description locates packages under.
fn base<'a>(
    input: &'a GenerateInput<'_>,
    source: Option<&gearbox_ir::SourceId>,
    what: &str,
) -> Result<&'a Path, GenerateError> {
    match source {
        Some(source) => input
            .source_roots
            .get(source)
            .map(std::path::PathBuf::as_path)
            .ok_or_else(|| invalid(format!("{what}: source {source} is unavailable"))),
        None => input
            .product_dir
            .ok_or_else(|| invalid(format!("{what}: needs the product description directory"))),
    }
}

fn package_dir(base: &Path, rel: &str, what: &str) -> Result<std::path::PathBuf, GenerateError> {
    let rel = RelPath::new(rel).map_err(|e| invalid(format!("{what}: {e}")))?;
    let root = base
        .canonicalize()
        .map_err(|e| invalid(format!("{what}: {e}")))?;
    let directory = root
        .join(rel.as_str())
        .canonicalize()
        .map_err(|e| invalid(format!("{what} {rel}: {e}")))?;
    if !directory.starts_with(&root) {
        return Err(invalid(format!("{what} {rel}: package escapes its source")));
    }
    Ok(directory)
}

fn hash(files: &[(String, Vec<u8>)]) -> String {
    let mut hasher = blake3::Hasher::new();
    for (path, bytes) in files {
        hasher.update(path.as_bytes());
        hasher.update(&[0]);
        hasher.update(&(bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    }
    hasher.finalize().to_hex().to_string()
}

/// A package mounted under `src-app/mfe_packages/<folder>`, its `FrontX` pins
/// set to the shell's.
struct Mounted {
    name: String,
    version: Value,
    folder: String,
    aligned: Vec<Aligned>,
    /// Of the package as written, before its pins were aligned.
    hash: String,
    files: PackageFiles,
}

impl Mounted {
    fn aligned_json(&self) -> Vec<Value> {
        self.aligned
            .iter()
            .map(|a| json!({"package": a.package, "from": a.from, "to": a.to}))
            .collect()
    }
}

fn mount(
    dir: &Path,
    what: &str,
    carries: &BTreeMap<String, String>,
) -> Result<Mounted, GenerateError> {
    let mut manifest = read_json(&dir.join("package.json"))?;
    let name = str_field(&manifest, "name", what)?.to_owned();
    let folder = dir
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| invalid(format!("{what}: no directory name")))?
        .to_owned();
    let files = walk(dir, |rel| INPUT_NPM_LOCKS.contains(&rel))?;
    let hash = hash(&files);
    let aligned = align(&mut manifest, carries);
    let mut mounted = Vec::with_capacity(files.len());
    for (path, bytes) in files {
        let bytes = if path == "package.json" && !aligned.is_empty() {
            let mut text =
                serde_json::to_vec_pretty(&manifest).map_err(|e| invalid(e.to_string()))?;
            text.push(b'\n');
            text
        } else {
            bytes
        };
        mounted.push((
            format!("frontend/src-app/mfe_packages/{folder}/{path}"),
            bytes,
        ));
    }
    Ok(Mounted {
        name,
        version: manifest["version"].clone(),
        folder,
        aligned,
        hash,
        files: mounted,
    })
}

pub(super) fn files(input: &GenerateInput<'_>) -> Result<Vec<FileEntry>, GenerateError> {
    let Some(frontend) = &input.lock.frontend else {
        return Ok(Vec::new());
    };
    if input.lock.ui.is_some() {
        return Err(invalid(
            "a product has `ui` or `frontend`, not both: they ship the same UI image",
        ));
    }

    // The shell: a FrontX workspace that mounts micro-frontends and builds them.
    let shell_dir = package_dir(
        base(input, frontend.source.as_ref(), "FrontX shell")?,
        &frontend.shell,
        "FrontX shell",
    )?;
    let shell_manifest = read_json(&shell_dir.join("package.json"))?;
    let shell_name = str_field(&shell_manifest, "name", "FrontX shell")?.to_owned();
    let shell_version = str_field(&shell_manifest, "version", &shell_name)?.to_owned();
    if shell_manifest["packageManager"]
        .as_str()
        .is_some_and(|manager| !manager.starts_with("npm@"))
    {
        return Err(invalid(format!(
            "{shell_name}: FrontX supports npm workspaces"
        )));
    }
    let mounts = shell_manifest["workspaces"]
        .as_array()
        .is_some_and(|w| w.iter().any(|g| g.as_str() == Some(MFE_WORKSPACE)));
    if !mounts {
        return Err(invalid(format!(
            "{shell_name}: a FrontX shell lists `{MFE_WORKSPACE}` in its npm workspaces"
        )));
    }
    if shell_manifest["scripts"]["build"].as_str().is_none() {
        return Err(invalid(format!(
            "{shell_name}: a FrontX shell has a `build` script"
        )));
    }
    let carries = carried(&shell_dir, &shell_manifest)?;
    let npm_lock = if let Some(path) = &frontend.npm_lock {
        let (npm, bytes) = super::ui::read_npm_lock(input, path)?;
        let root = &npm["packages"][""];
        let same_dependencies = [
            "dependencies",
            "devDependencies",
            "optionalDependencies",
            "peerDependencies",
        ]
        .into_iter()
        .all(|key| {
            root[key].as_object().filter(|d| !d.is_empty())
                == shell_manifest[key].as_object().filter(|d| !d.is_empty())
        });
        if !matches!(npm["lockfileVersion"].as_u64(), Some(2 | 3))
            || root["name"] != shell_manifest["name"]
            || root["version"] != shell_manifest["version"]
            || root["workspaces"] != shell_manifest["workspaces"]
            || !same_dependencies
        {
            return Err(invalid(format!(
                "npm lock `{path}` must be a v2 or v3 lock for the assembled FrontX workspace"
            )));
        }
        Some((
            json!({"path": path, "blake3": blake3::hash(&bytes).to_hex().to_string()}),
            bytes,
        ))
    } else {
        None
    };
    // The libraries the product brings, each under its own directory name;
    // one the shell has there gives way.
    let mut names = BTreeSet::new();
    let mut dirs = BTreeSet::new();
    let mut libraries = Vec::new();
    for library in &frontend.libraries {
        let what = format!("library {}", library.package);
        let dir = package_dir(
            base(
                input,
                library.source.as_ref().or(frontend.source.as_ref()),
                &what,
            )?,
            &library.package,
            &what,
        )?;
        if dir.join("mfe.json").is_file() {
            return Err(invalid(format!(
                "{what} has an mfe.json: list it under `mfes`"
            )));
        }
        let mounted = mount(&dir, &what, &carries)?;
        if !names.insert(mounted.name.clone()) || !dirs.insert(mounted.folder.clone()) {
            return Err(invalid(format!(
                "{}: mounted twice, or two packages share `{}`",
                mounted.name, mounted.folder
            )));
        }
        libraries.push(mounted);
    }

    let mut mfe_files = Vec::new();

    // The micro-frontends, each under its own directory name.
    let mut mounted = Vec::new();
    for mfe in &frontend.mfes {
        let what = format!("micro-frontend {}", mfe.package);
        if let Some(absent) = mfe
            .requires
            .iter()
            .find(|id| !input.lock.gears.contains_key(*id))
        {
            return Err(invalid(format!("{what} requires absent backend {absent}")));
        }
        let dir = package_dir(
            base(
                input,
                mfe.source.as_ref().or(frontend.source.as_ref()),
                &what,
            )?,
            &mfe.package,
            &what,
        )?;
        let mfe_json = read_json(&dir.join("mfe.json"))
            .map_err(|_| invalid(format!("{what}: a micro-frontend has an mfe.json")))?;
        let extensions: Vec<Value> = mfe_json["extensions"]
            .as_array()
            .map(|all| {
                all.iter()
                    .map(|e| json!({"id": e["id"], "domain": e["domain"], "route": e["route"]}))
                    .collect()
            })
            .unwrap_or_default();
        let mut package = mount(&dir, &what, &carries)?;
        if !names.insert(package.name.clone()) || !dirs.insert(package.folder.clone()) {
            return Err(invalid(format!(
                "{}: mounted twice, or two packages share `{}`",
                package.name, package.folder
            )));
        }
        mfe_files.append(&mut package.files);
        mounted.push(json!({
            "name": package.name,
            "version": package.version,
            "directory": package.folder,
            "requires": mfe.requires,
            "extensions": extensions,
            "aligned": package.aligned_json(),
            "blake3": package.hash,
        }));
    }

    // Keep only the shell's shared packages that have no replacement.
    // All mounts are known so a product MFE can replace a shell library too.
    let own_mfes = own_mfes(&shell_dir)?;
    let shell_files = walk(&shell_dir, |rel| {
        rel.strip_prefix("src-app/mfe_packages/")
            .and_then(|r| r.split('/').next())
            .is_some_and(|dir| own_mfes.contains(dir) || dirs.contains(dir))
            || rel == "public/generated-mfe-manifests.json"
            || INPUT_NPM_LOCKS.contains(&rel)
            || GENERATED.contains(&rel)
    })?;
    let shell_hash = hash(&shell_files);
    let mut out_files: Vec<_> = shell_files
        .into_iter()
        .map(|(path, bytes)| (format!("frontend/{path}"), bytes))
        .collect();
    for library in &mut libraries {
        out_files.append(&mut library.files);
    }
    out_files.append(&mut mfe_files);

    let lock = json!({
        "schemaVersion": 1,
        "productLockHash": input.lock.product.lock_hash,
        "entryPoints": frontend.entry_points,
        "npmLock": npm_lock.as_ref().map(|(metadata, _)| metadata),
        "shell": {
            "name": shell_name,
            "version": shell_version,
            "carries": carries,
            "blake3": shell_hash,
        },
        "mfes": mounted,
        "libraries": libraries.iter().map(|l| json!({
            "name": l.name,
            "version": l.version,
            "directory": l.folder,
            "aligned": l.aligned_json(),
            "blake3": l.hash,
        })).collect::<Vec<_>>(),
    });
    let mut out = Vec::new();
    for (path, bytes) in out_files {
        out.push(super::ui::file(&path, bytes)?);
    }
    if let Some((_, bytes)) = npm_lock {
        out.push(super::ui::file("frontend/package-lock.json", bytes)?);
    }
    let mut lock_bytes = serde_json::to_vec_pretty(&lock).map_err(|e| invalid(e.to_string()))?;
    lock_bytes.push(b'\n');
    out.push(super::ui::file("frontend/frontx.lock.json", lock_bytes)?);

    deployment_files(input, &mut out)?;
    Ok(out)
}

fn deployment_files(
    input: &GenerateInput<'_>,
    out: &mut Vec<FileEntry>,
) -> Result<(), GenerateError> {
    let render = |key: &str, ctx: minijinja::Value| -> Result<Vec<u8>, GenerateError> {
        Ok(super::templates::render("FrontX", input.templates.get(key)?, ctx)?.into_bytes())
    };
    out.push(super::ui::file(
        "frontend/Dockerfile",
        render("frontx/Dockerfile", minijinja::context! {})?,
    )?);
    out.push(super::ui::file(
        "frontend/.dockerignore",
        render("frontx/dockerignore", minijinja::context! {})?,
    )?);
    let nginx_ctx = if input.lock.kubernetes.is_some() {
        let gateway = input
            .lock
            .applications
            .iter()
            .find(|a| a.gears.iter().any(|id| id.as_str() == "api-gateway"))
            .ok_or_else(|| invalid("a FrontX frontend needs an API Gateway application"))?;
        let port = gateway
            .service_port
            .ok_or_else(|| invalid("the API Gateway application has no service port"))?;
        minijinja::context! { gateway => gateway.name.as_str(), gateway_port => port }
    } else {
        minijinja::context! {}
    };
    out.push(super::ui::file(
        "frontend/nginx.conf",
        render("frontx/nginx.conf", nginx_ctx)?,
    )?);
    if input.lock.kubernetes.is_none() {
        return Ok(());
    }
    // The same deployment as `ui`'s: one UI image per product, under `ui` values.
    let product = input.lock.product.id.as_str();
    let helm_ctx =
        minijinja::context! { name => format!("{product}-frontend"), port => super::ui::UI_PORT };
    for (key, name) in [
        ("helm/ui/deployment.yaml", "frontend-deployment.yaml"),
        ("helm/ui/service.yaml", "frontend-service.yaml"),
    ] {
        let body = super::templates::render_helm(
            "FrontX chart",
            input.templates.get(key)?,
            helm_ctx.clone(),
        )?;
        out.push(super::ui::file(
            &format!("helm/{product}/templates/{name}"),
            body.into_bytes(),
        )?);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pin_the_shell_carries_is_set_to_the_shells_and_recorded() {
        let carries = BTreeMap::from([
            (
                "@gears-frontx/react".to_owned(),
                "0.2.0-alpha.15".to_owned(),
            ),
            ("@gears-frontx/mfes".to_owned(), "0.4.0".to_owned()),
            ("@gears-frontx/optional".to_owned(), "2.0.0".to_owned()),
        ]);
        let mut manifest = json!({
            "dependencies": {"@gears-frontx/react": "0.2.0-alpha.0", "@gears-frontx/ui-kit": "0.4.10"},
            "devDependencies": {"@gears-frontx/mfes": "npm:other@0.4.0", "@gears-frontx/optional": "file:../optional"},
            "optionalDependencies": {"@gears-frontx/optional": "1.0.0", "@gears-frontx/react": "^0.2.0"},
            "peerDependencies": {"@gears-frontx/react": "*", "@gears-frontx/mfes": "0.3.0"}
        });
        let changed = align(&mut manifest, &carries);
        assert_eq!(changed.len(), 3);
        assert_eq!(changed[0].package, "@gears-frontx/react");
        assert_eq!(changed[0].from, "0.2.0-alpha.0");
        assert_eq!(
            manifest["dependencies"]["@gears-frontx/react"],
            "0.2.0-alpha.15"
        );
        assert_eq!(manifest["dependencies"]["@gears-frontx/ui-kit"], "0.4.10");
        assert_eq!(manifest["peerDependencies"]["@gears-frontx/react"], "*");
        assert_eq!(manifest["peerDependencies"]["@gears-frontx/mfes"], "0.4.0");
        assert_eq!(
            manifest["optionalDependencies"]["@gears-frontx/optional"],
            "2.0.0"
        );
        assert_eq!(
            manifest["optionalDependencies"]["@gears-frontx/react"],
            "^0.2.0"
        );
        assert_eq!(
            manifest["devDependencies"]["@gears-frontx/mfes"],
            "npm:other@0.4.0"
        );
        assert_eq!(
            manifest["devDependencies"]["@gears-frontx/optional"],
            "file:../optional"
        );
    }

    #[test]
    fn only_an_exact_version_is_carried() {
        assert!(is_exact("0.4.0"));
        assert!(is_exact("0.2.0-alpha.16"));
        assert!(is_exact("v0.2.0+build.1"));
        assert!(!is_exact("0.2.0-"));
        assert!(!is_exact("0.2.0-alpha.*"));
        assert!(!is_exact("*"));
        assert!(!is_exact(">=0.2.0-0"));
        assert!(!is_exact("^0.4.0"));
        assert!(!is_exact("file:."));
    }

    #[test]
    fn a_shell_carries_its_workspace_packages_its_frontx_and_itself() {
        let dir =
            std::env::temp_dir().join(format!("gearbox-frontx-carries-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(dir.join("packages/react")).unwrap();
        std::fs::write(
            dir.join("packages/react/package.json"),
            r#"{"name":"@gears-frontx/react","version":"0.2.0-alpha.15"}"#,
        )
        .unwrap();
        let manifest = json!({
            "name": "@gears-frontx/frontx-template-shell", "version": "0.1.0-alpha.6",
            "dependencies": {"@gears-frontx/mfes": "0.4.0", "@gears-frontx/frontx-template-shell": "file:."}
        });
        let carries = carried(&dir, &manifest).unwrap();
        assert_eq!(
            carries,
            BTreeMap::from([
                (
                    "@gears-frontx/frontx-template-shell".to_owned(),
                    "0.1.0-alpha.6".to_owned()
                ),
                ("@gears-frontx/mfes".to_owned(), "0.4.0".to_owned()),
                (
                    "@gears-frontx/react".to_owned(),
                    "0.2.0-alpha.15".to_owned()
                ),
            ])
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
