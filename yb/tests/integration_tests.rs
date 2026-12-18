use std::fs;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use color_eyre::eyre::Result;
use yb::util::debug_temp_dir::DebugTempDir;

fn yb_cmd(cwd: &Path) -> Command {
    let mut cmd = assert_cmd::cargo::cargo_bin_cmd!("yb");
    cmd.current_dir(cwd).env_clear().env("NO_COLOR", "1");
    cmd
}

#[test]
fn yb_init_bare() -> Result<()> {
    let t = DebugTempDir::new()?;
    let path = t.path();
    yb_cmd(path).arg("init").assert().success();
    assert!(path.join("yocto").is_dir());
    assert!(path.join("yocto").join(".yb").is_dir());
    assert!(path.join("yocto").join("sources").is_dir());
    assert!(path.join("yocto").join("build").is_dir());
    Ok(())
}

#[test]
fn no_yb_init_over_existing() -> Result<()> {
    let t = DebugTempDir::new()?;
    let path = t.path();
    // first init should work
    yb_cmd(path).arg("init").assert().success();
    // second init should fail
    yb_cmd(path).arg("init").assert().code(1);
    Ok(())
}

#[test]
fn yb_init() -> Result<()> {
    let t = DebugTempDir::new()?;
    let path = t.path();
    let stream = create_stream_repo(path)?;
    let yb_env_dir = path.join("yocto");

    yb_cmd(path).arg("init").assert().success();
    yb_cmd(&yb_env_dir)
        .arg("stream")
        .arg("add")
        .arg(stream)
        .assert()
        .success();
    yb_cmd(&yb_env_dir)
        .arg("activate")
        .arg("zeus")
        .assert()
        .success();
    yb_cmd(&yb_env_dir).arg("sync").arg("-a").assert().success();

    let bblayers = fs::read_to_string(yb_env_dir.join("build/conf/bblayers.conf"))?;
    for layer in [
        "sources/poky/meta-poky",
        "sources/meta-openembedded/meta-oe",
    ] {
        let layer = yb_env_dir.join(layer);
        assert!(layer.join("conf/layer.conf").is_file());
        assert!(bblayers.contains(layer.to_str().unwrap()));
    }

    Ok(())
}

#[test]
fn yb_init_with_default_stream_and_spec() -> Result<()> {
    let t = DebugTempDir::new()?;
    let stream = create_stream_repo(t.path())?;

    yb_cmd(t.path())
        .arg("init")
        .arg("--default-stream")
        .arg(stream)
        .args(["--default-spec", "zeus"])
        .assert()
        .success();

    let active_spec = fs::read_to_string(t.path().join("yocto/.yb/active_spec.yaml"))?;
    assert!(active_spec.contains("name: zeus"));
    assert!(active_spec.contains("from_stream: default"));

    Ok(())
}

#[test]
fn yb_stream_set_url_changes_the_named_streams_upstream_remote() -> Result<()> {
    let t = DebugTempDir::new()?;
    let original = create_stream_repo(t.path())?;
    let env_dir = t.path().join("yocto");
    yb_cmd(t.path()).arg("init").assert().success();
    yb_cmd(&env_dir)
        .args(["stream", "add", "--name", "release"])
        .arg(&original)
        .assert()
        .success();
    yb_cmd(&env_dir)
        .args(["activate", "zeus"])
        .assert()
        .success();

    let checkout = env_dir.join(".yb/streams/release/contents");
    let repo = git2::Repository::open(&checkout)?;
    repo.remote_rename("origin", "mirror")?;
    repo.remote("origin", original.to_str().unwrap())?;
    let original_tip = repo.refname_to_id("HEAD")?;

    let relocated = t.path().join("relocated");
    fs::rename(&original, &relocated)?;
    fs::write(relocated.join("README.md"), "Stream moved")?;
    commit_fixture_repo(&relocated);

    yb_cmd(&env_dir)
        .args(["stream", "set-url", "release"])
        .arg(&relocated)
        .assert()
        .success();
    assert_eq!(
        repo.find_remote("mirror")?.url()?,
        relocated.to_str().unwrap()
    );
    assert_eq!(
        repo.find_remote("origin")?.url()?,
        original.to_str().unwrap()
    );
    assert_eq!(repo.refname_to_id("HEAD")?, original_tip);

    yb_cmd(&env_dir)
        .args(["stream", "update"])
        .assert()
        .success();
    assert!(checkout.join("README.md").is_file());

    Ok(())
}

#[test]
fn yb_status_reports_text_and_porcelain_on_stdout() -> Result<()> {
    let t = DebugTempDir::new()?;
    let yocto_dir = t.path().join("yocto");
    yb_cmd(t.path()).arg("init").assert().success();

    for name in ["clean", "dirty"] {
        let repo = yocto_dir.join("sources").join(name);
        fs::create_dir(&repo)?;
        fs::write(repo.join("tracked.txt"), "original")?;
        init_fixture_repo(&repo);
    }
    fs::write(yocto_dir.join("sources/dirty/tracked.txt"), "modified")?;

    let text = yb_cmd(&yocto_dir)
        .args(["status", "--no-fetch", "--skip-unremarkable", "--log"])
        .assert()
        .success();
    let stdout = std::str::from_utf8(&text.get_output().stdout)?;
    assert!(stdout.contains("dirty:\n    on branch 'zeus'"));
    assert!(stdout.contains("Create fixture"));
    assert!(stdout.contains("     M tracked.txt"));
    assert!(!stdout.contains("clean:"));

    let porcelain = yb_cmd(&yocto_dir)
        .args(["status", "--porcelain", "--no-fetch", "--skip-unremarkable"])
        .assert()
        .success();
    let status: serde_json::Value = serde_json::from_slice(&porcelain.get_output().stdout)?;
    let source_dirs = status["source_dirs"].as_array().unwrap();
    assert_eq!(source_dirs.len(), 2);
    assert_eq!(source_dirs[0]["OnDiskRepo"]["is_workdir_dirty"], false);
    assert_eq!(source_dirs[1]["OnDiskRepo"]["is_workdir_dirty"], true);
    assert!(
        source_dirs[1]["OnDiskRepo"]
            .get("worktree_changes")
            .is_none()
    );

    Ok(())
}

#[cfg(unix)]
#[test]
fn yb_twice_bake_skips_missing_runfiles_and_runs_available_tasks() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let t = DebugTempDir::new()?;
    yb_cmd(t.path()).arg("init").assert().success();
    let build = t.path().join("yocto/build");
    let history = build.join("tmp/yb-support/history/20261217132822/example-1.0");
    let runfiles = build.join("tmp/work/example/temp");
    fs::create_dir_all(&history)?;
    fs::create_dir_all(&runfiles)?;

    for (task, start_time) in [("do_fetch", 1), ("do_compile", 2)] {
        let record = serde_json::json!({
            "PN": "example",
            "PV": "1",
            "T": runfiles,
            "WORKDIR": build.join("tmp/work/example"),
            "class_version": "2",
            "start_time": start_time,
            "log_file": format!("log.{task}"),
            "mc": "",
            "postfunc_runfiles": [],
            "prefunc_runfiles": [],
            "task": task,
            "task_file": "example.bb",
            "task_runfile": format!("run.{task}"),
        });
        fs::write(
            history.join(format!("{task}.json")),
            serde_json::to_vec(&record)?,
        )?;
    }

    let available = runfiles.join("run.do_compile");
    fs::write(&available, "#!/bin/sh\nprintf '%s\\n' 'fixture task ran'\n")?;
    fs::set_permissions(&available, fs::Permissions::from_mode(0o755))?;

    let dry_run = yb_cmd(&build).arg("tb").assert().success();
    let stdout = std::str::from_utf8(&dry_run.get_output().stdout)?;
    let stderr = std::str::from_utf8(&dry_run.get_output().stderr)?;
    assert!(stderr.contains("skipping example:do_fetch because its runfile is missing"));
    assert!(stderr.contains("would run example:do_compile"));
    assert!(!stdout.contains("fixture task ran"));

    let execution = yb_cmd(&build).args(["tb", "--execute"]).assert().success();
    let stdout = std::str::from_utf8(&execution.get_output().stdout)?;
    let stderr = std::str::from_utf8(&execution.get_output().stderr)?;
    assert!(stderr.contains("skipping example:do_fetch because its runfile is missing"));
    assert!(stdout.contains("fixture task ran"));
    Ok(())
}

struct PokyRemoteSwitchFixture {
    upstream: PathBuf,
    fork: PathBuf,
    yocto_dir: PathBuf,
    old_checkout: PathBuf,
}

fn create_poky_remote_switch_fixture(
    root: &Path,
    remote_key: &str,
) -> Result<PokyRemoteSwitchFixture> {
    let upstream = root.join("upstream-poky");
    let fork = root.join("fork-poky");
    let stream = root.join("stream");
    let yocto_dir = root.join("yocto");

    let conf = upstream.join("meta-poky/conf");
    fs::create_dir_all(&conf)?;
    fs::write(conf.join("layer.conf"), "")?;
    init_fixture_repo(&upstream);
    Command::new("git")
        .arg("clone")
        .arg(&upstream)
        .arg(&fork)
        .assert()
        .success();

    fs::create_dir(&stream)?;
    let upstream_url = serde_json::to_string(&upstream)?;
    let remote = if remote_key == "extra-remotes" {
        format!("upstream: {{ url: {upstream_url} }}")
    } else {
        format!("- {upstream_url}")
    };
    fs::write(
        stream.join("basic.yaml"),
        format!(
            "header:\n  name: zeus\nrepos:\n  poky:\n    url: {}\n    refspec: zeus\n    {remote_key}:\n      {remote}\n    layers:\n      meta-poky:\n",
            serde_json::to_string(&fork)?
        ),
    )?;
    init_fixture_repo(&stream);
    yb_cmd(root)
        .args(["init", "--default-stream"])
        .arg(&stream)
        .args(["--default-spec", "zeus"])
        .assert()
        .success();

    let old_checkout = yocto_dir.join("sources/old-poky");
    Command::new("git")
        .args(["clone", "--origin", "vendor"])
        .arg(&upstream)
        .arg(&old_checkout)
        .assert()
        .success();
    fs::rename(&upstream, root.join("offline-poky"))?;

    Ok(PokyRemoteSwitchFixture {
        upstream,
        fork,
        yocto_dir,
        old_checkout,
    })
}

#[test]
fn yb_status_warns_when_the_current_branch_tracks_an_obsolete_remote() -> Result<()> {
    let t = DebugTempDir::new()?;
    let PokyRemoteSwitchFixture {
        upstream,
        fork,
        yocto_dir,
        old_checkout,
    } = create_poky_remote_switch_fixture(t.path(), "obsolete-remotes")?;

    let mut config = git2::Repository::open(&old_checkout)?.config()?;
    config.set_str("remote.vendor.url", "fixture:old-poky")?;
    config.set_str(
        &format!("url.{}.insteadOf", upstream.display()),
        "fixture:old-poky",
    )?;

    let text = yb_cmd(&yocto_dir)
        .args(["status", "--skip-unremarkable"])
        .assert()
        .success();
    let stdout = std::str::from_utf8(&text.get_output().stdout)?;
    assert!(stdout.contains(&format!(
        "the current branch tracks remote 'vendor' with obsolete URL '{}'",
        upstream.display()
    )));
    assert!(stdout.contains(&format!(
        "the active spec expects '{}' for 'poky'",
        fork.display()
    )));

    let porcelain = yb_cmd(&yocto_dir)
        .args(["status", "--porcelain"])
        .assert()
        .success();
    let status: serde_json::Value = serde_json::from_slice(&porcelain.get_output().stdout)?;
    let obsolete =
        &status["source_dirs"][0]["OnDiskRepo"]["corresponding_spec_repo"]["ObsoleteRemote"];
    assert_eq!(obsolete["matching_remote_name"], "vendor");
    assert_eq!(obsolete["obsolete_url"], upstream.to_str().unwrap());
    assert_eq!(obsolete["spec_repo"]["url"], fork.to_str().unwrap());
    assert_eq!(obsolete["is_tracked_by_current_branch"], true);
    assert_eq!(status["missing_repos"], serde_json::json!([]));

    // Use a different spelling of the fork URL, as with the HTTPS and SSH URLs for a repo.
    Command::new("git")
        .current_dir(&old_checkout)
        .args(["remote", "add", "-f", "alternate"])
        .arg(fork.join(".git"))
        .assert()
        .success();
    Command::new("git")
        .current_dir(&old_checkout)
        .args(["branch", "--set-upstream-to=alternate/zeus"])
        .assert()
        .success();

    let text = yb_cmd(&yocto_dir)
        .args(["status", "--skip-unremarkable"])
        .assert()
        .success();
    assert!(text.get_output().stdout.is_empty());

    let porcelain = yb_cmd(&yocto_dir)
        .args(["status", "--porcelain"])
        .assert()
        .success();
    let status: serde_json::Value = serde_json::from_slice(&porcelain.get_output().stdout)?;
    let obsolete =
        &status["source_dirs"][0]["OnDiskRepo"]["corresponding_spec_repo"]["ObsoleteRemote"];
    assert_eq!(obsolete["is_tracked_by_current_branch"], false);
    assert_eq!(status["missing_repos"], serde_json::json!([]));

    let current_checkout = yocto_dir.join("sources/poky");
    Command::new("git")
        .arg("clone")
        .arg(&fork)
        .arg(&current_checkout)
        .assert()
        .success();
    Command::new("git")
        .current_dir(&current_checkout)
        .args(["remote", "add", "upstream"])
        .arg(&upstream)
        .assert()
        .success();

    let porcelain = yb_cmd(&yocto_dir)
        .args(["status", "--porcelain"])
        .assert()
        .success();
    let status: serde_json::Value = serde_json::from_slice(&porcelain.get_output().stdout)?;
    let repos = &status["source_dirs"];
    assert!(repos[0]["OnDiskRepo"]["corresponding_spec_repo"].is_null());
    let current = &repos[1]["OnDiskRepo"]["corresponding_spec_repo"]["RemoteMatch"];
    assert_eq!(current["matching_remote_name"], "origin");
    assert_eq!(current["spec_repo_name"], "poky");
    assert_eq!(status["missing_repos"], serde_json::json!([]));

    Ok(())
}

#[test]
fn yb_sync_moves_legacy_checkouts_to_the_spec_url_and_preserves_divergent_branches() -> Result<()> {
    let t = DebugTempDir::new()?;
    let PokyRemoteSwitchFixture {
        upstream,
        fork,
        yocto_dir,
        old_checkout,
    } = create_poky_remote_switch_fixture(t.path(), "extra-remotes")?;
    fs::write(fork.join("fork.txt"), "new upstream content")?;
    commit_fixture_repo(&fork);
    let fork_tip = git2::Repository::open(&fork)?.refname_to_id("refs/heads/zeus")?;
    let repo = git2::Repository::open(&old_checkout)?;
    let old_tip = repo.refname_to_id("refs/heads/zeus")?;

    let active_spec = fs::read_to_string(yocto_dir.join(".yb/active_spec.yaml"))?;
    assert!(active_spec.contains("obsolete-remotes:"));
    assert!(!active_spec.contains("extra-remotes:"));

    let dry_run = yb_cmd(&yocto_dir).arg("sync").assert().success();
    let stdout = std::str::from_utf8(&dry_run.get_output().stdout)?;
    assert!(stdout.contains("MigrateRepoSyncAction"));
    assert_eq!(repo.remotes()?.len(), 1);
    assert_eq!(repo.refname_to_id("refs/heads/zeus")?, old_tip);

    yb_cmd(&yocto_dir)
        .args(["sync", "--apply"])
        .assert()
        .success();
    assert_eq!(repo.refname_to_id("refs/heads/zeus")?, fork_tip);
    assert_eq!(repo.config()?.get_string("branch.zeus.remote")?, "origin");
    assert_eq!(repo.find_remote("origin")?.url()?, fork.to_str().unwrap());
    assert_eq!(
        repo.find_remote("vendor")?.url()?,
        upstream.to_str().unwrap()
    );

    let dry_run = yb_cmd(&yocto_dir).arg("sync").assert().success();
    assert!(std::str::from_utf8(&dry_run.get_output().stdout)?.contains("actions: []"));

    Command::new("git")
        .current_dir(&old_checkout)
        .args(["checkout", "-b", "experiment", "--track", "vendor/zeus"])
        .assert()
        .success();
    fs::write(old_checkout.join("experiment.txt"), "local work")?;
    commit_fixture_repo(&old_checkout);
    let local_tip = repo.refname_to_id("refs/heads/experiment")?;
    let refused = yb_cmd(&yocto_dir)
        .args(["sync", "--apply"])
        .assert()
        .failure();
    let stderr = std::str::from_utf8(&refused.get_output().stderr)?;
    assert!(stderr.contains("branch 'experiment' contains commits absent from 'zeus'"));
    assert_eq!(repo.head()?.target(), Some(local_tip));
    assert_eq!(
        repo.config()?.get_string("branch.experiment.remote")?,
        "vendor"
    );
    assert_eq!(repo.remotes()?.len(), 2);

    Ok(())
}

#[test]
fn yb_sync_preserves_local_commits_when_the_new_remote_has_the_same_upstream_tip() -> Result<()> {
    let t = DebugTempDir::new()?;
    let PokyRemoteSwitchFixture {
        fork,
        yocto_dir,
        old_checkout,
        ..
    } = create_poky_remote_switch_fixture(t.path(), "obsolete-remotes")?;
    fs::write(old_checkout.join("local.txt"), "local work")?;
    commit_fixture_repo(&old_checkout);
    let repo = git2::Repository::open(&old_checkout)?;
    let local_tip = repo.refname_to_id("refs/heads/zeus")?;

    yb_cmd(&yocto_dir)
        .args(["sync", "--apply"])
        .assert()
        .success();
    assert_eq!(repo.head()?.target(), Some(local_tip));
    assert_eq!(repo.config()?.get_string("branch.zeus.remote")?, "origin");
    assert_eq!(repo.find_remote("origin")?.url()?, fork.to_str().unwrap());

    let next_sync = yb_cmd(&yocto_dir)
        .args(["sync", "--apply"])
        .assert()
        .success();
    assert!(std::str::from_utf8(&next_sync.get_output().stdout)?.contains("actions: []"));
    assert_eq!(repo.head()?.target(), Some(local_tip));

    Ok(())
}

#[cfg(unix)]
#[test]
fn yb_upgrade_with_default_stream_and_spec() -> Result<()> {
    let t = DebugTempDir::new()?;
    let stream = create_stream_repo(t.path())?;
    let yocto_dir = t.path().join("yocto");

    yocto_cmd(&yocto_dir, &yocto_dir.join("sources/poky"))?
        .arg("upgrade")
        .arg("--default-stream")
        .arg(stream)
        .args(["--default-spec", "zeus"])
        .assert()
        .success();

    let active_spec = fs::read_to_string(yocto_dir.join(".yb/active_spec.yaml"))?;
    assert!(active_spec.contains("name: zeus"));
    assert!(active_spec.contains("from_stream: default"));

    Ok(())
}

#[cfg(unix)]
fn yocto_cmd(yocto_dir: &Path, poky_dir: &Path) -> Result<Command> {
    use std::os::unix::fs::PermissionsExt;

    let build_dir = yocto_dir.join("build");
    let scripts_dir = poky_dir.join("scripts");
    fs::create_dir_all(&build_dir)?;
    fs::create_dir_all(&scripts_dir)?;

    let setup_script = scripts_dir.join("oe-buildenv-internal");
    fs::write(&setup_script, "#!/bin/sh\n")?;
    fs::set_permissions(&setup_script, fs::Permissions::from_mode(0o755))?;
    let path = std::env::var_os("PATH").unwrap_or_default();
    let path =
        std::env::join_paths(std::iter::once(scripts_dir).chain(std::env::split_paths(&path)))?;

    let mut cmd = yb_cmd(yocto_dir);
    cmd.env("PATH", path).env("BBPATH", build_dir);
    Ok(cmd)
}

#[cfg(unix)]
#[test]
fn yb_upgrade() -> Result<()> {
    let t = DebugTempDir::new()?;
    let yocto_dir = t.path().join("yocto");

    yocto_cmd(&yocto_dir, &yocto_dir.join("sources/poky"))?
        .arg("upgrade")
        .assert()
        .success();

    assert!(yocto_dir.join(".yb/yb.yaml").is_file());
    Ok(())
}

#[cfg(unix)]
#[test]
fn yb_init_fails_on_yocto_env() -> Result<()> {
    let t = DebugTempDir::new()?;
    let yocto_dir = t.path().join("yocto");

    let mut cmd = yocto_cmd(&yocto_dir, &yocto_dir.join("sources/poky"))?;
    let assert = cmd.arg("init").assert().failure();
    let stderr = std::str::from_utf8(&assert.get_output().stderr)?;
    assert!(stderr.contains("cannot init yb env within an activated Yocto environment"));

    Ok(())
}

#[cfg(unix)]
#[test]
fn bare_poky_not_supported() -> Result<()> {
    let t = DebugTempDir::new()?;
    let poky_dir = t.path().join("poky");

    let mut cmd = yocto_cmd(&poky_dir, &poky_dir)?;
    let assert = cmd.arg("upgrade").assert().failure();
    let stderr = std::str::from_utf8(&assert.get_output().stderr)?;
    assert!(stderr.contains("Bare poky environments are not supported"));
    Ok(())
}

fn create_stream_repo(root: &Path) -> Result<PathBuf> {
    let mut spec = String::from("header:\n  name: zeus\nrepos:\n");
    for (name, layers) in [
        ("poky", ["meta", "meta-poky"].as_slice()),
        (
            "meta-openembedded",
            [
                "meta-networking",
                "meta-python",
                "meta-filesystems",
                "meta-webserver",
                "meta-oe",
            ]
            .as_slice(),
        ),
    ] {
        let repo = root.join(name);
        let url = serde_json::to_string(&repo)?;
        spec.push_str(&format!(
            "  {name}:\n    url: {url}\n    refspec: zeus\n    layers:\n"
        ));

        for layer in layers {
            let conf = repo.join(layer).join("conf");
            fs::create_dir_all(&conf)?;
            fs::write(conf.join("layer.conf"), "")?;
            spec.push_str(&format!("      {layer}:\n"));
        }
        init_fixture_repo(&repo);
    }

    let stream = root.join("stream");
    fs::create_dir(&stream)?;
    fs::write(stream.join("basic.yaml"), spec)?;
    init_fixture_repo(&stream);

    Ok(stream)
}

fn init_fixture_repo(path: &Path) {
    Command::new("git")
        .current_dir(path)
        .args(["init", "-b", "zeus"])
        .assert()
        .success();
    commit_fixture_repo(path);
}

fn commit_fixture_repo(path: &Path) {
    Command::new("git")
        .current_dir(path)
        .args(["add", "."])
        .assert()
        .success();
    Command::new("git")
        .current_dir(path)
        .args([
            "-c",
            "user.name=yb tests",
            "-c",
            "user.email=yb-tests@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            "Create fixture",
        ])
        .assert()
        .success();
}
