use async_trait::async_trait;
use clap::value_parser;
use color_eyre::Help;
use console::Style;
use indicatif::MultiProgress;
use itertools::Itertools;
use multi_index_map::MultiIndexMap;
use serde::de::Error;
use serde::{Deserialize, Deserializer};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::File;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::time::{Duration, SystemTime};
use std::{cmp, io};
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

    fn is_executable(&self) -> bool {
        let metadata = self.task_runfile().metadata().unwrap();
        metadata.mode() & 0o111 != 0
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

async fn launch<P: AsRef<OsStr>>(
    p: P,
    mp: MultiProgress,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = Command::new(p);

    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());

    let mut child = cmd.spawn().expect("failed to spawn command");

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
    let join_handle = tokio::spawn(async move {
        //println!("child status was: {}", status);
        child
            .wait()
            .await
            .expect("child process encountered an error")
    });

    while let Some(line) = map.next().await {
        let line_str = line.1?;
        mp.suspend(|| println!("{}", Style::from_dotted_str("dim").apply_to(line_str)));
    }

    let status = join_handle.await?;
    println!("Process terminated with status: {}", status);

    status.exit_ok().map_err(|e| e.into())
}

#[async_trait]
impl SubcommandRunner for TwiceBakeCommand {
    async fn run(&self, config: &mut Config, mp: &MultiProgress) -> YbResult<()> {
        let context = require_tool_context(config)?;

        let mut tmpdir_to_history_dir_map = HashMap::new();
        let mut map = MultiIndexYbSupportHistoryFileMap::default();

        // Iterate over each tmpdir
        for tmpdir in find_tmpdirs(context.build_dir()) {
            let span = info_span!("looking at tmpdir", dir = tmpdir.path().to_str());
            let _guard = span.enter();

            // Locate the yb-support build history directory
            let history_dir = tmpdir.path().join("yb-support/history/");
            let maybe_history_dir = history_dir.is_dir().then(|| history_dir.clone());
            tmpdir_to_history_dir_map
                .insert(tmpdir.path().to_path_buf(), maybe_history_dir.clone());
            if maybe_history_dir.is_none() {
                continue;
            }

            // Underneath the history directory, each subdir represents a build.
            let mut history_subdir_walker = WalkDir::new(history_dir)
                .min_depth(1)
                .max_depth(1)
                .into_iter()
                .flatten()
                .filter(|e| e.path().is_dir())
                .sorted_by_key(|e| cmp::Reverse(e.metadata().unwrap().modified().unwrap()));

            let latest_history_dir = history_subdir_walker
                .nth(self.previous as usize - 1)
                .unwrap();

            // fn systemtime_strftime<T>(dt: T) -> String
            // where
            //     T: Into<OffsetDateTime>,
            // {
            //     dt.into()
            //         .format(format_description!("[weekday repr:short], [day] [month repr:short] [year] [hour]:[minute]:[second] [offset_hour][offset_minute]"))
            //         .unwrap()
            // }

            mp.note(format!(
                "selected history dir = {:?}",
                latest_history_dir.path()
            ));

            // Iterate over subdirectories, each of which represents a PF
            let pf_walker = WalkDir::new(latest_history_dir.path())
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

        if tmpdir_to_history_dir_map.is_empty() {
            return Err(
                eyre::eyre!("didn't find any tmp dirs - have you run a build yet?")
                    .suppress_backtrace(true),
            );
        }

        if tmpdir_to_history_dir_map.iter().all(|t| t.1.is_none()) {
            return Err(eyre::eyre!(
                "found one or more tmp dirs, but not yb-support/history/ directories"
            )
            .suggestion("ensure INHERIT contains yb-support class")
            .suppress_backtrace(true));
        }

        if map.is_empty() {
            mp.warn("no tasks found - did the last bitbake run do anything?");
            return Ok(());
        }

        if !self.execute {
            for entry in map.iter_by_start_time() {
                if !entry.is_executable() {
                    mp.warn(format!(
                        "would skip Python task {}:{}",
                        entry.pn, entry.task
                    ));
                    continue;
                }

                mp.note(format!("would run {}:{}", entry.pn, entry.task));
            }

            mp.warn("dry run only - pass the -e/--execute flag to run tasks");
        } else {
            enum RunOrSkip {
                Run(PathBuf),
                Skip(PathBuf),
            }

            let mut ps = vec![];
            for entry in map.iter_by_start_time() {
                let p = entry.task_runfile().clone();
                if entry.is_executable() {
                    ps.push(RunOrSkip::Run(p));
                } else {
                    ps.push(RunOrSkip::Skip(p));
                }
            }

            let count = ps.len();
            for (i, p) in ps.iter().enumerate() {
                match p {
                    RunOrSkip::Run(p) => {
                        mp.note(format!("[{}/{}] running {}", i, count, p.to_str().unwrap()));
                        launch(p, mp.clone()).await.unwrap();
                    }
                    RunOrSkip::Skip(p) => {
                        mp.warn(format!("skipping Python task {}", p.to_str().unwrap()));
                    }
                }
            }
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
