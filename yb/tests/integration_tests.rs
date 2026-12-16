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
