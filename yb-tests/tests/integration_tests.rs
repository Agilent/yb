use std::fs;
use std::path::PathBuf;

use crate::common::DebugTempDir;
use crate::common::yb_cmd;
use assert_cmd::Command;
use color_eyre::eyre::Result;
use concurrent_git_pool_proc_macros::clone_repos;

mod common;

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
    let conf_repo = create_yb_conf_repo()?;

    let t = DebugTempDir::new()?;
    let path = t.path();

    let yb_env_dir = path.join("yocto");

    yb_cmd(path).arg("init").assert().success();
    yb_cmd(&yb_env_dir)
        .arg("stream")
        .arg("add")
        .arg(conf_repo.path.path())
        .assert()
        .success();
    yb_cmd(&yb_env_dir)
        .arg("activate")
        .arg("zeus")
        .assert()
        .success();
    yb_cmd(&yb_env_dir).arg("sync").arg("-a").assert().success();

    Ok(())
}

#[test]
fn yb_init_with_default_stream_and_spec() -> Result<()> {
    let conf_repo = create_yb_conf_repo()?;
    let t = DebugTempDir::new()?;

    yb_cmd(t.path())
        .arg("init")
        .arg("--default-stream")
        .arg(conf_repo.path.path())
        .args(["--default-spec", "zeus"])
        .assert()
        .success();

    let active_spec = fs::read_to_string(t.path().join("yocto/.yb/active_spec.yaml"))?;
    assert!(active_spec.contains("name: zeus"));
    assert!(active_spec.contains("from_stream: default"));

    Ok(())
}

#[cfg(unix)]
#[test]
fn yb_upgrade_with_default_stream_and_spec() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let conf_repo = create_yb_conf_repo()?;
    let t = DebugTempDir::new()?;
    let yocto_dir = t.path().join("yocto");
    let build_dir = yocto_dir.join("build");
    let scripts_dir = yocto_dir.join("sources/poky/scripts");
    fs::create_dir_all(&build_dir)?;
    fs::create_dir_all(&scripts_dir)?;

    let setup_script = scripts_dir.join("oe-buildenv-internal");
    fs::write(&setup_script, "#!/bin/sh\n")?;
    fs::set_permissions(&setup_script, fs::Permissions::from_mode(0o755))?;
    let path = std::env::join_paths(
        std::iter::once(scripts_dir)
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )?;

    yb_cmd(&yocto_dir)
        .env("PATH", path)
        .env("BBPATH", &build_dir)
        .arg("upgrade")
        .arg("--default-stream")
        .arg(conf_repo.path.path())
        .args(["--default-spec", "zeus"])
        .assert()
        .success();

    let active_spec = fs::read_to_string(yocto_dir.join(".yb/active_spec.yaml"))?;
    assert!(active_spec.contains("name: zeus"));
    assert!(active_spec.contains("from_stream: default"));

    Ok(())
}

async fn setup_yocto_env() -> Result<YoctoEnv> {
    let t = DebugTempDir::new()?;
    let path = t.path();

    let yocto_dir = path.join("yocto");
    fs::create_dir(&yocto_dir)?;

    let sources_dir = yocto_dir.join("sources");
    fs::create_dir(&sources_dir)?;

    clone_repos! {
        "https://github.com/yoctoproject/poky.git" in &sources_dir,
        "https://github.com/openembedded/meta-openembedded.git" in &sources_dir,
    }

    let build_dir = yocto_dir.join("build");
    let conf_dir = build_dir.join("conf");
    let bblayers = conf_dir.join("bblayers.conf");
    fs::create_dir_all(conf_dir).unwrap();
    let mut contents =
        r##"# POKY_BBLAYERS_CONF_VERSION is increased each time build/conf/bblayers.conf
# changes incompatibly
POKY_BBLAYERS_CONF_VERSION = "2"

BBPATH = "${TOPDIR}"
BBFILES ??= ""
BBLAYERS ?= " "##
            .to_string();

    contents += sources_dir.join("poky").to_str().unwrap();
    contents.push(' ');
    contents += sources_dir.join("meta-openembedded").to_str().unwrap();
    contents.push('"');

    fs::write(bblayers, contents).unwrap();

    Command::new("sh")
        .current_dir(&yocto_dir)
        .arg("-c")
        .arg(". sources/poky/oe-init-build-env")
        .unwrap();

    let path_var = std::env::var("PATH").unwrap();
    let path_var = format!(
        "{}:{}:{}",
        sources_dir.join("poky").join("scripts").to_str().unwrap(),
        sources_dir
            .join("poky")
            .join("bitbake")
            .join("bin")
            .to_str()
            .unwrap(),
        path_var
    );

    Ok(YoctoEnv {
        root: t,
        sources_dir,
        yocto_dir,
        build_dir,
        path_var,
    })
}

struct YoctoEnv {
    root: DebugTempDir,
    sources_dir: PathBuf,
    yocto_dir: PathBuf,
    build_dir: PathBuf,
    path_var: String,
}

#[tokio::test]
async fn yb_upgrade() -> Result<()> {
    // Test that `yb upgrade` can upgrade an existing Yocto env
    let env = setup_yocto_env().await?;

    yb_cmd(env.yocto_dir)
        .arg("upgrade")
        .env("PATH", env.path_var)
        .env("BBPATH", env.build_dir.to_str().unwrap())
        .assert()
        .success();

    Ok(())
}

#[tokio::test]
async fn yb_init_fails_on_yocto_env() -> Result<()> {
    // Test that `yb init` fails inside a Yocto env
    let env = setup_yocto_env().await?;

    let output = yb_cmd(env.yocto_dir)
        .arg("init")
        .env("PATH", env.path_var)
        .env("BBPATH", env.build_dir.to_str().unwrap())
        .output()
        .unwrap();

    let stderr = std::str::from_utf8(&output.stderr)?;
    assert!(stderr.contains("cannot init yb env within an activated Yocto environment"));

    Ok(())
}

fn create_yb_conf_repo() -> Result<GitRepo> {
    let dir = DebugTempDir::new().unwrap();
    let dir_path = dir.path().to_path_buf();

    Command::new("git")
        .arg("init")
        .current_dir(&dir_path)
        .output()?;

    let basic_yaml = include_bytes!("resources/confs/basic.yaml");
    fs::write(dir_path.join("basic.yaml"), basic_yaml).unwrap();

    Command::new("git")
        .current_dir(&dir_path)
        .arg("add")
        .arg("basic.yaml")
        .output()?;

    Command::new("git")
        .current_dir(&dir_path)
        .arg("commit")
        .arg("-m")
        .arg("'initial'")
        .output()?;

    Ok(GitRepo { path: dir })
}

#[derive(Debug)]
struct GitRepo {
    path: DebugTempDir,
}
