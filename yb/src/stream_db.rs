use crate::errors::YbResult;
use crate::spec::{ActiveSpec, spec_yaml_options};
use crate::stream::Stream;
use crate::util::paths::is_hidden;
use eyre::Context;
use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use walkdir::WalkDir;

#[derive(Debug, Default)]
pub struct StreamDb {
    streams: BTreeMap<String, Stream>,
}

impl StreamDb {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn streams(&self) -> std::collections::btree_map::Iter<'_, String, Stream> {
        self.streams.iter()
    }

    pub fn is_empty(&self) -> bool {
        self.streams.is_empty()
    }

    pub fn has_broken(&self) -> bool {
        self.streams.values().any(Stream::is_broken)
    }

    pub fn broken_streams(&self) -> BTreeMap<String, Arc<eyre::Report>> {
        self.streams
            .iter()
            .filter_map(|(name, stream)| {
                stream.broken_reason().map(|reason| (name.clone(), reason))
            })
            .collect()
    }

    pub fn load(&mut self, path: PathBuf, name: String) -> YbResult<()> {
        let stream = Stream::load(path, name.clone())?;
        self.streams.insert(name, stream);

        Ok(())
    }

    pub fn load_all<P: AsRef<Path>>(&mut self, streams_dir: P) -> YbResult<()> {
        for d in WalkDir::new(streams_dir)
            .max_depth(1)
            .min_depth(1)
            .into_iter()
            .filter_entry(|e| !is_hidden(e))
        {
            let d = d?;
            if !d.file_type().is_dir() {
                continue;
            }

            let stream_name = d.file_name().to_str().unwrap().to_string();
            self.load(d.into_path(), stream_name)?;
        }

        Ok(())
    }

    pub fn find_spec_by_name<N: AsRef<str>>(&self, name: N) -> YbResult<Option<ActiveSpec>> {
        let mut ret = None;

        for (stream_name, stream) in &self.streams {
            if let Some(spec) = stream.get_spec_by_name(&name) {
                if ret.is_some() {
                    eyre::bail!("spec '{}' found in multiple streams", name.as_ref());
                }

                ret = Some(ActiveSpec {
                    spec: spec.clone(),
                    from_stream: stream_name.clone(),
                });
            }
        }

        Ok(ret)
    }

    pub fn stream(&self, name: &str) -> Option<&Stream> {
        self.streams.get(name)
    }

    pub fn stream_mut(&mut self, name: &str) -> Option<&mut Stream> {
        self.streams.get_mut(name)
    }

    pub fn load_active_spec(&self, active_spec_file_path: PathBuf) -> YbResult<ActiveSpec> {
        let active_spec_file = File::open(&active_spec_file_path)?;
        let active_spec: ActiveSpec =
            serde_saphyr::from_reader_with_options(active_spec_file, spec_yaml_options())
                .with_context(|| {
                    format!(
                        "failed to parse active spec file {}",
                        active_spec_file_path.display()
                    )
                })?;

        if let Some(stream) = self.stream(&active_spec.from_stream) {
            if stream.get_spec_by_name(active_spec.name()).is_none() {
                eyre::bail!(
                    "active spec '{}' claims to be a member of stream '{}', but it was not found there",
                    active_spec.name(),
                    active_spec.from_stream
                );
            }
        } else {
            eyre::bail!(
                "active spec '{}' refers to non-existent stream '{}'",
                active_spec.name(),
                active_spec.from_stream
            );
        }

        Ok(active_spec)
    }
}
