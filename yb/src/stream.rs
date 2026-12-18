use std::collections::HashMap;
use std::fmt;
use std::fmt::{Debug, Formatter};
use std::fs::File;
use std::path::PathBuf;

use std::sync::Arc;

use git2::Repository;
use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use crate::errors::YbResult;
use crate::spec::Spec;
use crate::util::git::{
    fetch_remote, get_remote_fetch_url, get_remote_name_for_current_branch, run_git,
};
use crate::util::paths::{is_hidden, is_yaml_file};

// TODO: don't make pub, move logic here?
const STREAM_CONFIG_FILE_VERSION: u32 = 1;
pub const STREAM_CONTENT_ROOT_SUBDIR: &str = "contents";
pub const STREAM_CONFIG_FILE: &str = "stream.yaml";

#[derive(Debug, Deserialize, Serialize, Eq, PartialEq)]
pub struct StreamConfig {
    format_version: u32,
}

impl Default for StreamConfig {
    fn default() -> Self {
        StreamConfig {
            format_version: STREAM_CONFIG_FILE_VERSION,
        }
    }
}

pub struct Stream {
    path: PathBuf,
    name: String,
    config: StreamConfig,
    specs: StreamSpecs,
}

impl Debug for Stream {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("Stream")
            .field("path", &self.path)
            .field("name", &self.name)
            .field("specs", &self.specs)
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}
//
// impl PartialEq for Stream {
//     fn eq(&self, other: &Self) -> bool {
//         self.path == other.path
//             && self.name == other.name
//             && self.specs == other.specs
//             && self.config == other.config
//     }
// }
//
// impl Eq for Stream {}

impl Stream {
    pub fn load(path: PathBuf, name: String) -> YbResult<Self> {
        let f = File::open(path.join(STREAM_CONFIG_FILE))?;
        let config: StreamConfig = serde_saphyr::from_reader(f)?;

        let stream_contents_dir = path.join(STREAM_CONTENT_ROOT_SUBDIR);
        Repository::discover(&stream_contents_dir)?;

        Ok(Stream {
            path,
            name,
            specs: Self::load_specs(stream_contents_dir)?,
            config,
        })
    }

    fn load_specs(stream_contents_dir: PathBuf) -> YbResult<StreamSpecs> {
        let mut specs = HashMap::new();

        // Iterate over each spec yaml
        for spec_yaml in WalkDir::new(&stream_contents_dir)
            .into_iter()
            .filter_entry(|e| !is_hidden(e))
            .filter(|e| is_yaml_file(e.as_ref().unwrap()))
        {
            let spec_path = spec_yaml?.into_path();
            match Spec::load(&spec_path) {
                Ok(spec) => {
                    specs.insert(spec.name(), spec);
                }
                Err(e) => {
                    // Error encountered while loading spec
                    return Ok(StreamSpecs::Broken(Arc::new(e)));
                }
            }
        }

        Ok(StreamSpecs::Loaded(specs))
    }

    pub fn fetch(&self) -> YbResult<()> {
        let repo = Repository::discover(self.path.join(STREAM_CONTENT_ROOT_SUBDIR))?;
        let remote_name = get_remote_name_for_current_branch(&repo)?
            .ok_or_else(|| eyre::eyre!("stream {} has no upstream remote", self.name))?;

        // Verify the name so fetch resolves it as a configured remote.
        get_remote_fetch_url(&repo, &remote_name)?;
        fetch_remote(&repo, &remote_name)
    }

    pub fn set_remote_url(&self, url: &str) -> YbResult<()> {
        let stream_contents_dir = self.path.join(STREAM_CONTENT_ROOT_SUBDIR);
        let repo = Repository::open(&stream_contents_dir)?;
        let remote_name = get_remote_name_for_current_branch(&repo)?
            .ok_or_else(|| eyre::eyre!("stream {} has no upstream remote", self.name))?;

        run_git(
            "remote",
            &[
                "set-url".as_ref(),
                "--".as_ref(),
                remote_name.as_ref(),
                url.as_ref(),
            ],
            Some(&stream_contents_dir),
        )?;

        Ok(())
    }

    pub fn pull(&mut self) -> YbResult<()> {
        let stream_contents_dir = self.path.join(STREAM_CONTENT_ROOT_SUBDIR);
        run_git(
            "pull",
            &["--ff-only".as_ref(), "--no-rebase".as_ref()],
            Some(&stream_contents_dir),
        )?;

        self.specs = Self::load_specs(stream_contents_dir)?;

        Ok(())
    }

    pub fn get_spec_by_name<S: AsRef<str>>(&self, name: S) -> Option<&Spec> {
        match &self.specs {
            StreamSpecs::Loaded(specs) => specs.get(name.as_ref()),
            StreamSpecs::Broken(..) => None,
        }
    }

    pub fn name(&self) -> &String {
        &self.name
    }

    pub fn is_broken(&self) -> bool {
        matches!(self.specs, StreamSpecs::Broken(..))
    }

    pub fn broken_reason(&self) -> Option<Arc<eyre::Report>> {
        match &self.specs {
            StreamSpecs::Loaded(..) => None,
            StreamSpecs::Broken(e) => Some(e.clone()),
        }
    }

    pub fn specs<'a>(&'a self) -> Box<dyn Iterator<Item = (&'a String, &'a Spec)> + 'a> {
        match &self.specs {
            StreamSpecs::Loaded(specs) => Box::new(specs.iter()),
            StreamSpecs::Broken(..) => Box::new(std::iter::empty()),
        }
    }
}

#[derive(Debug)]
pub enum StreamSpecs {
    Loaded(HashMap<String, Spec>),
    Broken(Arc<eyre::Report>),
}
