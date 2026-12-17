use async_trait::async_trait;
use clap::value_parser;
use color_eyre::Help;
use console::Style;
use eyre::WrapErr;
use indicatif::MultiProgress;
use itertools::Itertools;
use multi_index_map::MultiIndexMap;
use serde::de::Error;
use serde::{Deserialize, Deserializer};
use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::time::{Duration, SystemTime};
use tokio::io::AsyncBufReadExt;
use tokio::process::Command;
use tokio_stream::wrappers::LinesStream;
use tokio_stream::{Stream, StreamExt, StreamMap};
use tracing::info_span;
use walkdir::{DirEntry, WalkDir};

use crate::Config;
use crate::commands::SubcommandRunner;
use crate::core::tool_context::require_tool_context;
use crate::errors::YbResult;
use crate::util::indicatif::MultiProgressHelpers;

/// Re-execute the most recent task(s) (by default) that BitBake ran.
#[derive(Debug, clap::Parser)]
#[clap(verbatim_doc_comment, visible_aliases = & ["twice_bake", "twicebake", "tb"])]
pub struct TwiceBakeCommand {
    /// By default, this command does a dry-run. Pass this flag to actually run tasks.
    #[clap(long, short)]
    execute: bool,

    /// Use the Nth most recent invocation of bitbake, rather than the most recent.
    #[clap(long, short, default_value_t = 1, id = "N", value_parser = value_parser!(u8).range(1..))]
    previous: u8,
    // /// By default, this command only executes tasks if they all belong to the same recipe (PN).
    // /// Pass this flag to disable that sanity check.
    // force: bool,
}

#[derive(Eq, PartialEq, Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
enum TaskOutcome {
    Fail,
    Success,
}

#[allow(unused)]
#[derive(Deserialize, MultiIndexMap, Debug)]
#[multi_index_derive(Debug)]
struct YbSupportHistoryFile {
    #[serde(rename = "PN")]
    #[multi_index(hashed_non_unique)]
    pn: String,
    #[serde(rename = "PV")]
    pv: String,
    #[serde(rename = "T")]
    t: PathBuf,
    #[serde(rename = "WORKDIR")]
    workdir: PathBuf,
    #[serde(deserialize_with = "deserialize_class_version")]
    class_version: u32,

    #[serde(default, deserialize_with = "deserialize_optional_timestamp")]
    #[multi_index(ordered_non_unique)]
    end_time: Option<SystemTime>,

    #[serde(deserialize_with = "deserialize_timestamp")]
    #[multi_index(ordered_non_unique)]
    start_time: SystemTime,

    log_file: String,
    mc: String,
    outcome: Option<TaskOutcome>,
    postfunc_runfiles: Vec<(String, String)>,
    prefunc_runfiles: Vec<(String, String)>,
    task: String,
    task_file: PathBuf,

    #[serde(rename = "task_runfile")]
    task_runfile_name: String,
}

impl YbSupportHistoryFile {
    fn task_runfile(&self) -> PathBuf {
        self.t.join(&self.task_runfile_name)
    }
}

fn deserialize_class_version<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u32, D::Error> {
    String::deserialize(deserializer)?
        .parse()
        .map_err(D::Error::custom)
}

fn deserialize_timestamp<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<SystemTime, D::Error> {
    system_time_from_seconds(f64::deserialize(deserializer)?)
}

fn deserialize_optional_timestamp<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<SystemTime>, D::Error> {
    Option::<f64>::deserialize(deserializer)?
        .map(system_time_from_seconds)
        .transpose()
}

fn system_time_from_seconds<E: Error>(seconds: f64) -> Result<SystemTime, E> {
    // Match the previous parser's conversion to whole nanoseconds before ordering tasks.
    let nanos = seconds.abs() * 1_000_000_000.0;
    if !nanos.is_finite() || nanos as u128 > Duration::MAX.as_nanos() {
        return Err(E::custom("timestamp is outside the range for SystemTime"));
    }

    let duration = Duration::from_nanos_u128(nanos as u128);
    let time = if seconds < 0.0 {
        SystemTime::UNIX_EPOCH.checked_sub(duration)
    } else {
        SystemTime::UNIX_EPOCH.checked_add(duration)
    };
    time.ok_or_else(|| E::custom("timestamp is outside the range for SystemTime"))
}

fn find_tmpdirs<P: AsRef<Path>>(build_dir: P) -> impl Iterator<Item = DirEntry> {
    WalkDir::new(build_dir)
        .min_depth(1)
        .max_depth(1)
        .into_iter()
        .flatten()
        .filter(|e| {
            if !e.path().is_dir() {
                return false;
            }

            let file_name = e.file_name().to_str().unwrap();
            if !(file_name == "tmp" || file_name.starts_with("tmp-")) {
                return false;
            }

            true
        })
}

struct BuildHistory {
    modified: SystemTime,
    dirs: Vec<PathBuf>,
}

fn select_history_dirs(build_dir: &Path, previous: u8) -> YbResult<Vec<PathBuf>> {
    let mut tmpdirs = find_tmpdirs(build_dir).peekable();
    if tmpdirs.peek().is_none() {
        return Err(
            eyre::eyre!("didn't find any tmp dirs - have you run a build yet?")
                .suppress_backtrace(true),
        );
    }

    let mut history_roots = tmpdirs
        .map(|tmpdir| tmpdir.into_path().join("yb-support/history"))
        .filter(|path| path.is_dir())
        .peekable();
    if history_roots.peek().is_none() {
        return Err(eyre::eyre!(
            "found one or more tmp dirs, but not yb-support/history/ directories"
        )
        .suggestion("ensure INHERIT contains yb-support class")
        .suppress_backtrace(true));
    }

    let mut builds = HashMap::new();
    for history_root in history_roots {
        let entries = WalkDir::new(history_root)
            .min_depth(1)
            .max_depth(1)
            .into_iter()
            .filter_ok(|entry| entry.path().is_dir());

        // The history directory name is the BUILDNAME shared across multiconfigs.
        for entry in entries {
            let entry = entry?;
            let modified = entry.metadata()?.modified()?;
            let build = builds
                .entry(entry.file_name().to_owned())
                .or_insert_with(|| BuildHistory {
                    modified,
                    dirs: Vec::new(),
                });
            build.modified = build.modified.max(modified);
            build.dirs.push(entry.into_path());
        }
    }

    let build_count = builds.len();
    builds
        .into_iter()
        .sorted_unstable_by(|(name, build), (other_name, other)| {
            (other.modified, other_name).cmp(&(build.modified, name))
        })
        .nth(usize::from(previous) - 1)
        .map(|(_, build)| build.dirs)
        .ok_or_else(|| {
            eyre::eyre!("requested build history entry {previous}, but found {build_count}")
                .suppress_backtrace(true)
        })
}

async fn launch(path: &Path, mp: MultiProgress) -> YbResult<()> {
    let mut cmd = Command::new(path);

    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());

    let mut child = cmd.spawn()?;

    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();

    let stdout_reader: Pin<Box<dyn Stream<Item = io::Result<String>> + Send>> =
        Box::pin(LinesStream::new(tokio::io::BufReader::new(stdout).lines()));

    let stderr_reader: Pin<Box<dyn Stream<Item = io::Result<String>> + Send>> =
        Box::pin(LinesStream::new(tokio::io::BufReader::new(stderr).lines()));

    let mut map = StreamMap::new();
    map.insert("stdout", stdout_reader);
    map.insert("stderr", stderr_reader);

    // Ensure the child process is spawned in the runtime so it can
    // make progress on its own while we await for any output.
    let join_handle = tokio::spawn(async move { child.wait().await });

    while let Some(line) = map.next().await {
        let line_str = line.1?;
        mp.suspend(|| println!("{}", Style::from_dotted_str("dim").apply_to(line_str)));
    }

    let status = join_handle.await??;
    println!("Process terminated with status: {}", status);

    status.exit_ok()?;
    Ok(())
}

#[async_trait]
impl SubcommandRunner for TwiceBakeCommand {
    async fn run(&self, config: &mut Config, mp: &MultiProgress) -> YbResult<()> {
        let context = require_tool_context(config)?;
        let history_dirs = select_history_dirs(&context.build_dir(), self.previous)?;

        let mut map = MultiIndexYbSupportHistoryFileMap::default();

        for history_dir in history_dirs {
            let span = info_span!("looking at history dir", dir = %history_dir.display());
            let _guard = span.enter();

            mp.note(format!("selected history dir = {history_dir:?}"));

            // Iterate over subdirectories, each of which represents a PF
            let pf_walker = WalkDir::new(history_dir)
                .min_depth(1)
                .max_depth(1)
                .into_iter()
                .flatten()
                .filter(|e| e.path().is_dir());

            // Iterate over each task file in the PF subdir
            for pf in pf_walker {
                let task_glob_pattern = format!("{}/do_*.json", pf.path().to_str().unwrap());
                //mp.note(format!("PF={}", pf.file_name().to_str().unwrap()));

                for task_file in glob::glob(&task_glob_pattern).unwrap().flatten() {
                    tracing::info!("file: {:?}", task_file);

                    let file_handle = File::open(&task_file).unwrap();
                    let data: YbSupportHistoryFile = serde_json::from_reader(file_handle)?;
                    map.insert(data);
                }
            }
        }

        if map.is_empty() {
            mp.warn("no tasks found for the selected BitBake invocation");
            return Ok(());
        }

        enum TaskAction {
            WouldRun,
            WouldSkipPython,
            Run,
            SkipPython,
        }

        // The index iterator cannot be held across an await.
        let entries = map.iter_by_start_time().collect_vec();
        let count = entries.len();
        for (i, entry) in entries.into_iter().enumerate() {
            let path = entry.task_runfile();
            let metadata = match path.metadata() {
                Ok(metadata) => metadata,
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    mp.warn(format!(
                        "skipping {}:{} because its runfile is missing ({})",
                        entry.pn,
                        entry.task,
                        path.display()
                    ));
                    continue;
                }
                Err(err) => {
                    return Err(err)
                        .wrap_err_with(|| format!("failed to inspect runfile {}", path.display()));
                }
            };

            let action = if metadata.is_file() && metadata.mode() & 0o111 != 0 {
                if self.execute {
                    TaskAction::Run
                } else {
                    TaskAction::WouldRun
                }
            } else if self.execute {
                TaskAction::SkipPython
            } else {
                TaskAction::WouldSkipPython
            };

            match action {
                TaskAction::WouldSkipPython => mp.warn(format!(
                    "would skip Python task {}:{}",
                    entry.pn, entry.task
                )),
                TaskAction::WouldRun => mp.note(format!("would run {}:{}", entry.pn, entry.task)),
                TaskAction::SkipPython => {
                    mp.warn(format!("skipping Python task {}", path.display()))
                }
                TaskAction::Run => {
                    mp.note(format!("[{}/{}] running {}", i, count, path.display()));
                    launch(&path, mp.clone())
                        .await
                        .wrap_err_with(|| format!("failed to run {}", path.display()))?;
                }
            }
        }

        if !self.execute {
            mp.warn("dry run only - pass the -e/--execute flag to run tasks");
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_history_with_fractional_timestamps_and_optional_end_time() {
        let mut record = json!({
            "PN": "example",
            "PV": "1",
            "T": "temp",
            "WORKDIR": "work",
            "class_version": "1",
            "start_time": 1_700_000_000.123_456_7,
            "log_file": "log.do_compile",
            "mc": "",
            "prefunc_runfiles": [],
            "postfunc_runfiles": [],
            "task": "do_compile",
            "task_file": "example.bb",
            "task_runfile": "run.do_compile",
        });

        let history: YbSupportHistoryFile = serde_json::from_value(record.clone()).unwrap();
        assert_eq!(history.class_version, 1);
        assert_eq!(
            history.start_time,
            SystemTime::UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_768)
        );
        assert_eq!(history.end_time, None);

        record["end_time"] = json!(1_700_000_001.5);
        let history: YbSupportHistoryFile = serde_json::from_value(record).unwrap();
        assert_eq!(
            history.end_time,
            Some(SystemTime::UNIX_EPOCH + Duration::new(1_700_000_001, 500_000_000))
        );
    }
}
