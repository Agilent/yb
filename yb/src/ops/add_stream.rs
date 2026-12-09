use assert_cmd::Command;
use eyre::WrapErr;
use std::fs;
use std::fs::OpenOptions;
use std::path::PathBuf;

use git2::FetchOptions;
use git2::build::RepoBuilder;
use tempfile::Builder;

use crate::errors::YbResult;
use crate::stream::{STREAM_CONFIG_FILE, STREAM_CONTENT_ROOT_SUBDIR, Stream, StreamConfig};
use crate::util::git::ssh_agent_remote_callbacks;
use crate::yb_env::YbEnv;

#[derive(Default)]
pub struct AddStreamOptions {
    pub(crate) uri: String,
    pub(crate) name: Option<String>,
}

impl AddStreamOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn uri(&mut self, uri: String) -> &mut Self {
        self.uri = uri;
        self
    }

    pub fn name(&mut self, name: Option<String>) -> &mut Self {
        self.name = name;
        self
    }
}

pub fn op_add_stream(yb_env: &mut YbEnv, options: AddStreamOptions) -> YbResult<()> {
    let stream_name = options.name.clone().unwrap_or_else(|| "default".into());

    let tmpdir = Builder::new().prefix("yb").tempdir()?;
    let tmp_contents_dir = tmpdir.path().join(STREAM_CONTENT_ROOT_SUBDIR);

    let mut fetch_options = FetchOptions::new();
    fetch_options.remote_callbacks(ssh_agent_remote_callbacks());

    // Clone the stream
    RepoBuilder::new()
        .fetch_options(fetch_options)
        .clone(&options.uri, tmp_contents_dir.as_ref())?;

    // Write the config file
    let config = StreamConfig::default();
    let config_file_path = tmpdir.path().join(STREAM_CONFIG_FILE);
    let f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&config_file_path)
        .context(format!(
            "failed to open file {:?} for writing",
            config_file_path
        ))?;
    serde_yaml::to_writer(f, &config)?;

    let stream_dir = yb_env.streams_dir();
    if !stream_dir.is_dir() {
        println!("creating dir: {:?}", stream_dir);
        fs::create_dir(&stream_dir)?;
    }

    let stream_root_dir = stream_dir.join(&stream_name);
    if stream_root_dir.exists() {
        eyre::bail!("a stream with name {} already exists", &stream_name);
    }

    // Try to load stream
    Stream::load(PathBuf::from(tmpdir.path()), stream_name.clone())?;

    // Everything was OK, so move into stream directory
    let mut mv_cmd = Command::new("mv");
    mv_cmd.arg(tmpdir.keep()).arg(&stream_root_dir);
    mv_cmd.assert().success();

    yb_env.stream_db_mut().load(stream_root_dir, stream_name)?;
    yb_env.refresh_active_spec_status()?;

    println!("yb {:?}", yb_env);

    Ok(())
}
