use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use git2::{Repository, Signature};
use tempfile::TempDir;

use super::add_stream::{AddStreamOptions, op_add_stream};
use super::update_stream::op_update_stream;
use crate::core::tool_context::{ToolContext, YoctoEnvironment};
use crate::spec::ActiveSpec;
use crate::status_calculator::{StatusCalculatorOptions, compute_status};
use crate::yb_env::{ActiveSpecStatus, YbEnv, try_discover_yb_env};

struct Fixture {
    root: TempDir,
    env: YbEnv,
}

impl Fixture {
    fn new() -> Self {
        let root = TempDir::new().unwrap();
        let yocto_dir = root.path().join("yocto");
        let build_dir = yocto_dir.join("build");
        let sources_dir = yocto_dir.join("sources");
        fs::create_dir_all(&build_dir).unwrap();
        fs::create_dir(&sources_dir).unwrap();

        let env = YbEnv::initialize(
            &yocto_dir,
            &YoctoEnvironment {
                build_dir,
                sources_dir,
                poky_layer: None,
            },
        )
        .unwrap();

        Self { root, env }
    }

    fn add_stream(&mut self, name: &str, spec_name: &str) -> PathBuf {
        let origin = self.root.path().join(name);
        Repository::init(&origin).unwrap();
        commit_spec(&origin, &spec_yaml(spec_name, "old-branch"));

        let mut options = AddStreamOptions::new();
        options
            .uri(origin.to_str().unwrap().to_string())
            .name(Some(name.to_string()));
        op_add_stream(&mut self.env, options).unwrap();

        origin
    }

    fn activate(&mut self, name: &str) {
        let spec = self.env.find_spec(name).unwrap().unwrap();
        self.env.activate_spec(spec).unwrap();
    }
}

fn spec_yaml(name: &str, branch: &str) -> String {
    format!(
        "header:\n  name: {name}\nrepos:\n  layer:\n    url: https://example.invalid/layer.git\n    refspec: {branch}\n"
    )
}

fn commit_spec(origin: &Path, yaml: &str) {
    fs::write(origin.join("spec.yaml"), yaml).unwrap();
    let repo = Repository::open(origin).unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(Path::new("spec.yaml")).unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let parent = repo.head().ok().map(|head| head.peel_to_commit().unwrap());
    let parents = parent.iter().collect::<Vec<_>>();
    let signature = Signature::now("Test", "test@example.invalid").unwrap();
    repo.commit(
        Some("HEAD"),
        &signature,
        &signature,
        "update spec",
        &tree,
        &parents,
    )
    .unwrap();
}

fn active_spec(env: &YbEnv) -> &ActiveSpec {
    let Some(ActiveSpecStatus::Active(spec)) = env.active_spec_status() else {
        panic!("expected an active spec");
    };

    spec
}

#[test]
fn added_streams_are_available_by_name_in_the_same_environment() {
    let mut fixture = Fixture::new();
    fixture.add_stream("zulu", "nightly");
    fixture.add_stream("alpha", "release");
    fixture.activate("nightly");

    let names = fixture
        .env
        .stream_db()
        .streams()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(names, ["alpha", "zulu"]);
    assert_eq!(active_spec(&fixture.env).from_stream, "zulu");

    let reloaded = try_discover_yb_env(fixture.root.path().join("yocto"))
        .unwrap()
        .unwrap();
    assert_eq!(active_spec(&reloaded).from_stream, "zulu");
    assert_eq!(active_spec(&reloaded).spec, active_spec(&fixture.env).spec);
}

#[test]
fn duplicate_spec_names_are_still_rejected() {
    let mut fixture = Fixture::new();
    fixture.add_stream("zulu", "nightly");
    fixture.add_stream("alpha", "nightly");

    let error = fixture.env.find_spec("nightly").unwrap_err();
    assert!(error.to_string().contains("found in multiple streams"));
}

#[test]
fn named_update_refreshes_active_snapshot_and_status_without_rediscovery() {
    let mut fixture = Fixture::new();
    let active_origin = fixture.add_stream("zulu", "nightly");
    let other_origin = fixture.add_stream("alpha", "release");
    fixture.activate("nightly");
    commit_spec(&active_origin, &spec_yaml("nightly", "new-branch"));
    commit_spec(&other_origin, &spec_yaml("release", "other-branch"));

    // A loaded command must not need to discover or parse its environment again.
    fs::remove_file(fixture.env.yb_dir().join("yb.yaml")).unwrap();
    let result = op_update_stream(
        &mut fixture.env,
        BTreeSet::from(["zulu".to_string()]),
        |_| {},
    )
    .unwrap();

    assert!(result.active_spec_updated);
    assert_eq!(
        active_spec(&fixture.env).spec.repos["layer"].refspec,
        "new-branch"
    );
    let other = fixture.env.find_spec("release").unwrap().unwrap();
    assert_eq!(other.spec.repos["layer"].refspec, "old-branch");

    let persisted = fixture
        .env
        .stream_db()
        .load_active_spec(fixture.env.yb_dir().join("active_spec.yaml"))
        .unwrap();
    assert_eq!(persisted.spec, active_spec(&fixture.env).spec);
    assert_eq!(persisted.from_stream, "zulu");

    let context = ToolContext::Yb(fixture.env);
    let options = StatusCalculatorOptions {
        no_fetch: true,
        ..Default::default()
    };
    let status = compute_status(&context, options).unwrap();
    assert_eq!(status.missing_repos.len(), 1);
    assert_eq!(status.missing_repos[0].spec_repo.refspec, "new-branch");
}

#[test]
fn updating_an_inactive_stream_preserves_the_active_snapshot() {
    let mut fixture = Fixture::new();
    let active_origin = fixture.add_stream("zulu", "nightly");
    let other_origin = fixture.add_stream("alpha", "release");
    fixture.activate("nightly");
    commit_spec(&active_origin, &spec_yaml("nightly", "new-branch"));
    commit_spec(&other_origin, &spec_yaml("release", "other-branch"));

    fixture
        .env
        .stream_db_mut()
        .stream_mut("zulu")
        .unwrap()
        .pull()
        .unwrap();
    let latest = fixture.env.find_spec("nightly").unwrap().unwrap();
    assert_eq!(latest.spec.repos["layer"].refspec, "new-branch");

    let reloaded = try_discover_yb_env(fixture.root.path().join("yocto"))
        .unwrap()
        .unwrap();
    assert_eq!(
        active_spec(&reloaded).spec.repos["layer"].refspec,
        "old-branch"
    );

    let result = op_update_stream(
        &mut fixture.env,
        BTreeSet::from(["alpha".to_string()]),
        |_| {},
    )
    .unwrap();

    assert!(!result.active_spec_updated);
    assert_eq!(
        active_spec(&fixture.env).spec.repos["layer"].refspec,
        "old-branch"
    );
    let other = fixture.env.find_spec("release").unwrap().unwrap();
    assert_eq!(other.spec.repos["layer"].refspec, "other-branch");
}

#[test]
fn repairing_a_broken_stream_restores_the_active_spec_in_memory() {
    let mut fixture = Fixture::new();
    let origin = fixture.add_stream("zulu", "nightly");
    fixture.activate("nightly");
    let stream_names = BTreeSet::from(["zulu".to_string()]);
    commit_spec(&origin, "header: [invalid\n");
    op_update_stream(&mut fixture.env, stream_names.clone(), |_| {}).unwrap();

    let Some(ActiveSpecStatus::StreamsBroken(broken)) = fixture.env.active_spec_status() else {
        panic!("expected a broken stream");
    };
    assert_eq!(
        broken.keys().map(String::as_str).collect::<Vec<_>>(),
        ["zulu"]
    );

    fs::remove_file(fixture.env.yb_dir().join("yb.yaml")).unwrap();
    commit_spec(&origin, &spec_yaml("nightly", "repaired-branch"));
    let result = op_update_stream(&mut fixture.env, stream_names, |_| {}).unwrap();

    assert!(result.active_spec_updated);
    assert_eq!(active_spec(&fixture.env).from_stream, "zulu");
    assert_eq!(
        active_spec(&fixture.env).spec.repos["layer"].refspec,
        "repaired-branch"
    );
}

#[test]
fn status_returns_an_error_if_a_stream_remains_broken() {
    let mut fixture = Fixture::new();
    let origin = fixture.add_stream("zulu", "nightly");
    fixture.activate("nightly");
    commit_spec(&origin, "header: [invalid\n");
    op_update_stream(
        &mut fixture.env,
        BTreeSet::from(["zulu".to_string()]),
        |_| {},
    )
    .unwrap();

    let context = ToolContext::Yb(fixture.env);
    let options = StatusCalculatorOptions {
        no_fetch: true,
        ..Default::default()
    };
    let error = compute_status(&context, options).unwrap_err();
    assert_eq!(
        error.to_string(),
        "cannot calculate status while streams are broken: zulu"
    );
}
