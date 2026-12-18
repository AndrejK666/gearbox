//! A product's `FrontX` frontend generates as the shell's workspace with the
//! picked micro-frontends mounted in it, their `FrontX` pins set to the shell's
//! and recorded, and the same UI workload the `ui` block ships.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test fixtures")]
#[path = "support/resolve_fixtures.rs"]
mod fixtures;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use gearbox_engine::TemplateSet;
use gearbox_engine::generate::GenerateInput;
use gearbox_ir::frontx::{FrontxLibrary, FrontxMfe, ProductFrontx};
use gearbox_ir::{Discovery, FileSet, ProfileId, RelPath, RuntimeCap};
use serde_json::{Value, json};

struct Tmp(PathBuf);

impl Tmp {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "gearbox-frontx-generate-{name}-{}",
            std::process::id()
        ));
        drop(std::fs::remove_dir_all(&dir));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        drop(std::fs::remove_dir_all(&self.0));
    }
}

fn write(path: &Path, body: impl AsRef<[u8]>) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

fn json_file(path: &Path, value: &Value) {
    write(path, serde_json::to_vec_pretty(value).unwrap());
}

/// A `FrontX` template shell: a workspace that mounts `src-app/mfe_packages/*`,
/// carries `@gears-frontx/react` of its own, and ships an example
/// micro-frontend and a shared library beside it.
fn shell(dir: &Path) {
    json_file(
        &dir.join("package.json"),
        &json!({"name": "@gears-frontx/frontx-template-shell", "version": "0.1.0-alpha.6",
            "workspaces": ["packages/*", "src-app/mfe_packages/*"],
            "scripts": {"build": "npm run build:mfes && vite build"},
            "dependencies": {"@gears-frontx/mfes": "0.4.0", "@gears-frontx/api": ">=0.2.0-0"}}),
    );
    json_file(
        &dir.join("packages/react/package.json"),
        &json!({"name": "@gears-frontx/react", "version": "0.2.0-alpha.15"}),
    );
    write(&dir.join("src-app/main.tsx"), "export {};\n");
    write(&dir.join("Dockerfile"), "FROM the-shells-own\n");
    write(&dir.join("node_modules/x/index.js"), "never copied\n");
    json_file(
        &dir.join("src-app/mfe_packages/demo-mfe/package.json"),
        &json!({"name": "@gears-frontx/demo-mfe", "version": "0.1.0"}),
    );
    json_file(
        &dir.join("src-app/mfe_packages/demo-mfe/mfe.json"),
        &json!({"extensions": []}),
    );
    json_file(
        &dir.join("src-app/mfe_packages/shared/package.json"),
        &json!({"name": "@demo/shared", "version": "0.1.0"}),
    );
}

/// A micro-frontend written against older `FrontX` than the shell carries.
fn mfe(dir: &Path) {
    json_file(
        &dir.join("package.json"),
        &json!({"name": "@demo/people-mfe", "version": "0.2.0",
            "dependencies": {"@gears-frontx/react": "0.2.0-alpha.0", "@gears-frontx/ui-kit": "0.4.10"},
            "peerDependencies": {"@gears-frontx/mfes": "*"}}),
    );
    json_file(
        &dir.join("mfe.json"),
        &json!({"extensions": [{"id": "people", "domain": "screen", "route": "/people"}]}),
    );
    write(&dir.join("src/lifecycle.tsx"), "export {};\n");
}

/// A library the micro-frontends share, written for another shell than the
/// template: the template has its own `shared`, which this one replaces.
fn library(dir: &Path) {
    json_file(
        &dir.join("package.json"),
        &json!({"name": "@demo/shared", "version": "0.3.0",
            "dependencies": {"@gears-frontx/react": "0.2.0-alpha.0"}}),
    );
    write(&dir.join("src/index.ts"), "export const shared = 1;\n");
}

fn generated(tmp: &Tmp, requires: &[&str], libraries: &[FrontxLibrary]) -> Result<FileSet, String> {
    generated_for(tmp, requires, libraries, "prod", None)
}

fn generated_for(
    tmp: &Tmp,
    requires: &[&str],
    libraries: &[FrontxLibrary],
    profile: &str,
    npm_lock: Option<&str>,
) -> Result<FileSet, String> {
    let product_dir = tmp.0.join("product");
    let shell_dir = product_dir.join("template-shell");
    if !shell_dir.join("package.json").is_file() {
        shell(&shell_dir);
    }
    mfe(&product_dir.join("screens/people-mfe"));
    library(&product_dir.join("screens/shared"));

    let mut gateway = fixtures::gear_with_caps(
        "api-gateway",
        &[RuntimeCap::Rest, RuntimeCap::RestHost],
        &["authn-resolver"],
    );
    gateway.serves.push(gearbox_ir::EndpointDecl {
        name: "rest".to_owned(),
        config_key: Some("bind_addr".to_owned()),
        default_port: Some(8087),
        via: None,
    });
    let authn = fixtures::descriptor("authn-resolver");
    let catalogue = fixtures::catalogue_of(vec![gateway, authn]);

    let mut intent = fixtures::kubernetes(&["api-gateway"], Discovery::Static);
    let prod = ProfileId::new("prod").unwrap();
    if let Some(gearbox_ir::DeploymentProfileDecl::Kubernetes { development, .. }) =
        intent.profiles.get_mut(&prod)
    {
        *development = true;
    }
    intent.frontend = Some(ProductFrontx {
        shell: "template-shell".into(),
        source: None,
        mfes: vec![FrontxMfe {
            package: "screens/people-mfe".into(),
            source: None,
            requires: requires
                .iter()
                .map(|id| fixtures::gid(id))
                .collect::<BTreeSet<_>>(),
        }],
        libraries: libraries.to_vec(),
        npm_lock: npm_lock.map(str::to_owned),
        entry_points: BTreeMap::from([("Portal".to_owned(), "/".to_owned())]),
    });
    let profile = ProfileId::new(profile).unwrap();
    let resolution = gearbox_engine::resolve::resolve(&catalogue, &intent, &profile);
    if resolution.has_errors() {
        return Err(format!("{:?}", resolution.diagnostics));
    }
    let lock = gearbox_engine::resolve::product::assemble(
        &catalogue,
        &intent,
        &resolution,
        BTreeMap::new(),
    );
    let source_roots = BTreeMap::from([(fixtures::source(), tmp.0.join("source"))]);
    gearbox_engine::generate(&GenerateInput {
        lock: &lock,
        source_roots: &source_roots,
        out_root: &tmp.0.join("out"),
        templates: TemplateSet::new(),
        product_dir: Some(&product_dir),
        catalogue: Some(&catalogue),
        registry: None,
    })
    .map(|out| out.files)
    .map_err(|e| e.to_string())
}

fn text<'a>(files: &'a FileSet, path: &str) -> &'a str {
    files
        .get(&RelPath::new(path).unwrap())
        .unwrap_or_else(|| panic!("no generated file at `{path}`"))
        .as_text()
        .unwrap()
}

fn has(files: &FileSet, path: &str) -> bool {
    files.get(&RelPath::new(path).unwrap()).is_some()
}

#[test]
fn a_frontx_frontend_mounts_its_micro_frontends_in_the_shell() {
    let tmp = Tmp::new("mount");
    let files = generated(&tmp, &["api-gateway"], &[]).unwrap();

    // The shell, without its own example, install output or root Dockerfile;
    // its shared library stays.
    text(&files, "frontend/package.json");
    text(&files, "frontend/src-app/main.tsx");
    text(&files, "frontend/src-app/mfe_packages/shared/package.json");
    assert!(!has(
        &files,
        "frontend/src-app/mfe_packages/demo-mfe/package.json"
    ));
    assert!(!has(&files, "frontend/node_modules/x/index.js"));
    assert!(!text(&files, "frontend/Dockerfile").contains("the-shells-own"));

    // The picked micro-frontend, under its directory name, its exact FrontX
    // pin set to the shell's; a package the shell does not carry and a peer
    // range are left as written.
    text(
        &files,
        "frontend/src-app/mfe_packages/people-mfe/src/lifecycle.tsx",
    );
    let manifest: Value = serde_json::from_str(text(
        &files,
        "frontend/src-app/mfe_packages/people-mfe/package.json",
    ))
    .unwrap();
    assert_eq!(
        manifest["dependencies"]["@gears-frontx/react"],
        "0.2.0-alpha.15"
    );
    assert_eq!(manifest["dependencies"]["@gears-frontx/ui-kit"], "0.4.10");
    assert_eq!(manifest["peerDependencies"]["@gears-frontx/mfes"], "*");

    let lock: Value = serde_json::from_str(text(&files, "frontend/frontx.lock.json")).unwrap();
    assert_eq!(lock["shell"]["name"], "@gears-frontx/frontx-template-shell");
    assert_eq!(
        lock["shell"]["carries"]["@gears-frontx/react"],
        "0.2.0-alpha.15"
    );
    assert_eq!(lock["shell"]["carries"]["@gears-frontx/mfes"], "0.4.0");
    // A range says what the shell accepts, not what it carries.
    assert!(lock["shell"]["carries"].get("@gears-frontx/api").is_none());
    assert_eq!(lock["entryPoints"]["Portal"], "/");
    let people = &lock["mfes"][0];
    assert_eq!(people["directory"], "people-mfe");
    assert_eq!(people["extensions"][0]["route"], "/people");
    assert_eq!(
        people["aligned"],
        json!([{"package": "@gears-frontx/react", "from": "0.2.0-alpha.0", "to": "0.2.0-alpha.15"}])
    );

    // The UI workload, under the umbrella's `ui` values.
    let nginx = text(&files, "frontend/nginx.conf");
    assert!(nginx.contains("location /cf/"), "{nginx}");
    assert!(
        nginx.contains("proxy_pass http://api-gateway:8087;"),
        "{nginx}"
    );
    let deployment = text(&files, "helm/fixture/templates/frontend-deployment.yaml");
    assert!(
        deployment.contains("name: fixture-frontend"),
        "{deployment}"
    );
    let values = text(&files, "helm/fixture/values.yaml");
    assert!(
        values.contains("image: gbx-fixture-frontend:0.0.0"),
        "{values}"
    );
}

#[test]
fn frontx_prunes_private_files_and_replaces_the_entire_mount() {
    let tmp = Tmp::new("pruned");
    let shell = tmp.0.join("product/template-shell");
    let package = tmp.0.join("product/screens/people-mfe");
    write(&shell.join(".npmrc"), "private registry configuration");
    write(&shell.join(".env.local"), "private shell environment");
    write(&shell.join("package-lock.json"), "shell package lock");
    write(&shell.join("npm-shrinkwrap.json"), "shell shrinkwrap");
    write(&shell.join("src-app/.private/cache.js"), "private cache");
    write(&shell.join("dist/output.js"), "generated shell artifact");
    write(&shell.join("src-app/charts/dist/chart.ts"), "nested source");
    write(&package.join(".env"), "private MFE environment");
    write(
        &shell.join("src-app/mfe_packages/people-mfe/package.json"),
        r#"{"name":"@demo/old-shell-library","version":"1.0.0"}"#,
    );
    write(
        &shell.join("src-app/mfe_packages/people-mfe/obsolete.ts"),
        "unrelated shell library",
    );
    let files = generated(&tmp, &["api-gateway"], &[]).unwrap();
    for omitted in [
        "frontend/.npmrc",
        "frontend/.env.local",
        "frontend/package-lock.json",
        "frontend/npm-shrinkwrap.json",
        "frontend/src-app/.private/cache.js",
        "frontend/dist/output.js",
        "frontend/src-app/mfe_packages/people-mfe/.env",
        "frontend/src-app/mfe_packages/people-mfe/obsolete.ts",
    ] {
        assert!(!has(&files, omitted), "{omitted} must not be copied");
    }
    assert_eq!(
        text(&files, "frontend/src-app/charts/dist/chart.ts"),
        "nested source"
    );
    assert!(has(
        &files,
        "frontend/src-app/mfe_packages/people-mfe/src/lifecycle.tsx"
    ));
}

#[test]
fn frontx_requires_npm_workspace_declarations() {
    let tmp = Tmp::new("workspace-format");
    let shell = tmp.0.join("product/template-shell");
    write(
        &shell.join("pnpm-workspace.yaml"),
        "packages:\n  - 'src-app/mfe_packages/*'\n",
    );
    let mut manifest = json!({
        "name": "@demo/shell",
        "version": "1.0.0",
        "scripts": {"build": "vite build"}
    });
    let manifest_path = shell.join("package.json");
    json_file(&manifest_path, &manifest);
    let err = generated(&tmp, &[], &[]).unwrap_err();
    assert!(err.contains("in its npm workspaces"), "{err}");

    manifest["workspaces"] = json!({"packages": ["src-app/mfe_packages/*"]});
    json_file(&manifest_path, &manifest);
    let err = generated(&tmp, &[], &[]).unwrap_err();
    assert!(err.contains("in its npm workspaces"), "{err}");

    manifest["workspaces"] = json!(["src-app/mfe_packages/*"]);
    manifest["packageManager"] = json!("yarn@4.0.0");
    json_file(&manifest_path, &manifest);
    let err = generated(&tmp, &[], &[]).unwrap_err();
    assert!(err.contains("FrontX supports npm workspaces"), "{err}");
}

#[test]
fn a_frontx_container_for_an_embedded_profile_has_its_nginx_config() {
    let tmp = Tmp::new("embedded");
    let files = generated_for(&tmp, &[], &[], "dev", None).unwrap();
    let dockerfile = text(&files, "frontend/Dockerfile");
    assert!(dockerfile.contains("COPY nginx.conf"), "{dockerfile}");
    assert!(
        dockerfile.contains("Set npm_lock in frontx_product"),
        "{dockerfile}"
    );
    assert!(dockerfile.contains("RUN npm ci"), "{dockerfile}");
    let nginx = text(&files, "frontend/nginx.conf");
    assert!(nginx.contains("location = /env.js"), "{nginx}");
    assert!(!nginx.contains("proxy_pass"), "{nginx}");
    assert!(!has(
        &files,
        "helm/fixture/templates/frontend-deployment.yaml"
    ));
}

#[test]
fn frontx_emits_only_the_product_npm_lock_and_checks_its_root() {
    let tmp = Tmp::new("npm-lock");
    let product = tmp.0.join("product");
    let lock_path = "locks/frontx.json";
    let manifest = json!({
        "name": "@gears-frontx/frontx-template-shell", "version": "0.1.0-alpha.6",
        "workspaces": ["packages/*", "src-app/mfe_packages/*"],
        "dependencies": {"@gears-frontx/mfes": "0.4.0", "@gears-frontx/api": ">=0.2.0-0"},
        "devDependencies": {}
    });
    let mut npm = json!({"lockfileVersion": 3, "packages": {"": manifest}});
    let bytes = serde_json::to_string(&npm).unwrap();
    write(&product.join(lock_path), &bytes);
    write(
        &product.join("template-shell/package-lock.json"),
        "shell lock",
    );
    write(
        &product.join("template-shell/npm-shrinkwrap.json"),
        "shell shrinkwrap",
    );
    let files = generated_for(&tmp, &[], &[], "prod", Some(lock_path)).unwrap();
    assert_eq!(text(&files, "frontend/package-lock.json"), bytes);
    assert!(!has(&files, "frontend/npm-shrinkwrap.json"));
    let lock: Value = serde_json::from_str(text(&files, "frontend/frontx.lock.json")).unwrap();
    assert_eq!(lock["npmLock"]["path"], lock_path);
    assert_eq!(
        lock["npmLock"]["blake3"],
        blake3::hash(bytes.as_bytes()).to_hex().as_str()
    );

    npm["packages"][""]["workspaces"] = json!(["packages/*"]);
    json_file(&product.join(lock_path), &npm);
    let err = generated_for(&tmp, &[], &[], "prod", Some(lock_path)).unwrap_err();
    assert!(
        err.contains("must be a v2 or v3 lock for the assembled FrontX workspace"),
        "{err}"
    );
}

#[cfg(unix)]
#[test]
fn frontx_npm_lock_stays_under_the_product_path() {
    let tmp = Tmp::new("external-npm-lock");
    let outside = tmp.0.join("outside.json");
    write(&outside, "{}");
    let product = tmp.0.join("product");
    std::fs::create_dir_all(&product).unwrap();
    std::os::unix::fs::symlink(outside, product.join("linked.json")).unwrap();
    let err = generated_for(&tmp, &[], &[], "prod", Some("linked.json")).unwrap_err();
    assert!(
        err.contains("npm lock escapes the product directory"),
        "{err}"
    );
}

#[test]
fn a_micro_frontend_that_requires_an_absent_gear_is_refused_at_resolve() {
    let tmp = Tmp::new("absent");
    let err = generated(&tmp, &["studio-user"], &[]).unwrap_err();
    assert!(err.contains("requires backend `studio-user`"), "{err}");
}

#[test]
fn a_library_the_product_brings_replaces_the_shells_and_is_aligned() {
    let tmp = Tmp::new("library");
    let shared = FrontxLibrary {
        package: "screens/shared".into(),
        source: None,
    };
    let files = generated(&tmp, &["api-gateway"], &[shared]).unwrap();

    text(&files, "frontend/src-app/mfe_packages/shared/src/index.ts");
    let manifest: Value = serde_json::from_str(text(
        &files,
        "frontend/src-app/mfe_packages/shared/package.json",
    ))
    .unwrap();
    assert_eq!(manifest["version"], "0.3.0");
    assert_eq!(
        manifest["dependencies"]["@gears-frontx/react"],
        "0.2.0-alpha.15"
    );

    let lock: Value = serde_json::from_str(text(&files, "frontend/frontx.lock.json")).unwrap();
    assert_eq!(lock["libraries"][0]["name"], "@demo/shared");
    assert_eq!(lock["libraries"][0]["directory"], "shared");
    assert_eq!(
        lock["libraries"][0]["aligned"],
        json!([{"package": "@gears-frontx/react", "from": "0.2.0-alpha.0", "to": "0.2.0-alpha.15"}])
    );
}

#[test]
fn a_micro_frontend_is_not_a_library() {
    let tmp = Tmp::new("not-library");
    let people = FrontxLibrary {
        package: "screens/people-mfe".into(),
        source: None,
    };
    let err = generated(&tmp, &["api-gateway"], &[people]).unwrap_err();
    assert!(err.contains("list it under `mfes`"), "{err}");
}

#[cfg(unix)]
#[test]
fn skipped_frontx_symlinks_are_ignored_and_copied_ones_are_rejected() {
    use std::os::unix::fs::symlink;

    let tmp = Tmp::new("symlinks");
    let package = tmp.0.join("product/screens/people-mfe");
    let external = tmp.0.join("outside");
    write(&external.join("private.js"), "private file");
    std::fs::create_dir_all(&package).unwrap();
    symlink(&external, package.join("dist")).unwrap();
    symlink(&external, package.join("node_modules")).unwrap();
    symlink(external.join("private.js"), package.join(".env")).unwrap();

    let files = generated(&tmp, &["api-gateway"], &[]).unwrap();
    assert!(!has(
        &files,
        "frontend/src-app/mfe_packages/people-mfe/dist/private.js"
    ));

    symlink(external.join("private.js"), package.join("external.js")).unwrap();
    let error = generated(&tmp, &["api-gateway"], &[]).unwrap_err();
    assert!(error.contains("symlinks are not copied"), "{error}");
}
