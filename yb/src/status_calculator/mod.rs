use eyre::WrapErr;
use git2::{Branch, ErrorCode, Repository, StatusOptions};
use itertools::Itertools;
use maplit::hashset;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::vec::IntoIter;
use std::{fs, io};

use crate::core::tool_context::ToolContext;
use crate::data_model::Layer;
use crate::data_model::git::{
    BranchStatus, CurrentCheckout, RemoteTrackingBranch, UpstreamBranchStatus, UpstreamComparison,
};
use crate::data_model::status::{
    CommitSummary, ComputedStatus, ComputedStatusEntry, CorrespondingSpecRepoStatus, MissingRepo,
    OnDiskNonRepoStatus, OnDiskRepoStatus, find_corresponding_spec_repo_for_repo,
};
use crate::errors::YbResult;
use crate::spec::{ActiveSpec, SpecRepo};
use crate::status_calculator::bblayers_manager::read_bblayers;
use crate::util::git::{
    check_repository_workdirs_unique, fetch_remote, format_short_statuses,
    get_current_local_branch, get_remote_for_current_branch, get_remote_tracking_branch, run_git,
};
use crate::util::paths::list_subdirectories_sorted;
use crate::yb_env::ActiveSpecStatus;

pub mod bblayers_manager;

#[derive(Default)]
pub struct StatusCalculatorOptions {
    pub no_fetch: bool,
    pub log: bool,
    pub include_worktree_changes: bool,
}

/// Compares a local branch (identified by `local_branch_name`) and remote tracking branch (`tracking_branch`)
/// to determine if the former is up-to-date, ahead, behind, or diverged from the latter.
pub fn compare_branch_to_remote_tracking_branch(
    repo: &Repository,
    local_branch_name: String,
    tracking_branch: &RemoteTrackingBranch,
) -> YbResult<UpstreamComparison> {
    let workdir = repo.workdir().unwrap_or_else(|| repo.path());
    let range = format!(
        "refs/heads/{local_branch_name}...{}",
        tracking_branch.to_string()
    );
    let output = run_git(
        "rev-list",
        &[
            "--left-right".as_ref(),
            "--count".as_ref(),
            range.as_ref(),
            "--".as_ref(),
        ],
        Some(workdir),
    )?;
    let (ahead, behind) = std::str::from_utf8(&output)?
        .trim_end()
        .split_once('\t')
        .ok_or_else(|| eyre::eyre!("unexpected git rev-list output"))?;

    Ok(match (ahead.parse()?, behind.parse()?) {
        (0, 0) => UpstreamComparison::UpToDate,
        (ahead, 0) => UpstreamComparison::Ahead(ahead),
        (0, behind) => UpstreamComparison::Behind(behind),
        (ahead, behind) => UpstreamComparison::Diverged { ahead, behind },
    })
}

/// Compares a local branch (`local_branch`) to its remote tracking branch via `compare_branch_to_remote_tracking_branch`.
/// Returns None if local branch has no remote tracking branch.
fn compare_branch_to_upstream(
    repo: &Repository,
    local_branch: &Branch,
) -> YbResult<Option<UpstreamBranchStatus>> {
    let local_branch_name = local_branch.name()?.unwrap().to_string();

    get_remote_tracking_branch(local_branch)?
        .map(|tracking_branch| -> YbResult<_> {
            compare_branch_to_remote_tracking_branch(repo, local_branch_name, &tracking_branch).map(
                |comparison| UpstreamBranchStatus {
                    upstream_comparison: comparison,
                    remote_tracking_branch: tracking_branch,
                },
            )
        })
        .transpose()
}

fn looks_like_layer_dir<P: AsRef<Path>>(path: P) -> bool {
    let path = path.as_ref();
    path.is_dir() && path.join("conf").join("layer.conf").is_file()
}

fn detect_layers<P: AsRef<Path>>(start_dir: P) -> YbResult<HashSet<Layer>> {
    // TODO depth?

    let start_dir = start_dir.as_ref();
    let layers = if looks_like_layer_dir(start_dir) {
        // The `start_dir` is itself a single layer
        hashset![Layer {
            path: start_dir.to_path_buf(),
            name: start_dir.file_name().unwrap().to_str().unwrap().to_string(),
        }]
    } else {
        // Detect layers under the path
        fs::read_dir(start_dir)?
            .filter_map(|r| r.ok().map(|r| r.path()))
            .filter(|r| looks_like_layer_dir(r))
            .map(|path| Layer {
                path: path.clone(),
                name: path.file_name().unwrap().to_str().unwrap().to_string(),
            })
            .collect()
    };

    Ok(layers)
}

fn read_recent_commits(repo: &Repository) -> YbResult<Vec<CommitSummary>> {
    let workdir = repo.workdir().unwrap_or_else(|| repo.path());
    let output = run_git(
        "log",
        &[
            OsStr::new("-5"),
            "--topo-order".as_ref(),
            "--no-show-signature".as_ref(),
            "--encoding=UTF-8".as_ref(),
            "--format=%h%x09%s".as_ref(),
            "HEAD".as_ref(),
            "--".as_ref(),
        ],
        Some(workdir),
    )?;

    String::from_utf8_lossy(&output)
        .lines()
        .map(|line| {
            let (short_id, subject) = line
                .split_once('\t')
                .ok_or_else(|| eyre::eyre!("unexpected git log output"))?;

            Ok(CommitSummary {
                short_id: short_id.to_string(),
                subject: subject.to_string(),
            })
        })
        .collect()
}

fn compute_repo_status(
    repo: Repository,
    path: &Path,
    options: &StatusCalculatorOptions,
    active_spec_repos: &HashMap<String, SpecRepo>,
) -> YbResult<OnDiskRepoStatus> {
    // See if we can map the repo to a spec repo first, so a repo pinned to a commit
    // (and thus possibly in detached HEAD, with no "current branch upstream") still
    // knows which remote to fetch below.
    let spec_repo_status = find_corresponding_spec_repo_for_repo(&repo, active_spec_repos)?;

    // First things first, do a 'git fetch'
    // TODO: fetch all remotes?
    if !options.no_fetch {
        let remote_to_fetch = match &spec_repo_status {
            Some(CorrespondingSpecRepoStatus::RemoteMatch(remote_match)) => {
                repo.find_remote(&remote_match.matching_remote_name).ok()
            }
            // Not part of the active spec - fall back to whatever the current branch tracks.
            None => get_remote_for_current_branch(&repo)?,
        };

        if let Some(remote) = remote_to_fetch {
            fetch_remote(&repo, &remote)?;
        }
    }

    let current_checkout = match repo.head_detached() {
        Ok(true) => Some(CurrentCheckout::Detached {
            commit: repo.head()?.peel_to_commit()?.id().to_string(),
        }),
        Ok(false) => get_current_local_branch(&repo)?
            .map(|b| -> YbResult<_> {
                let local_branch_name = b.name()?.unwrap().to_string();

                Ok(CurrentCheckout::Branch(BranchStatus {
                    local_branch_name,
                    upstream_branch_status: compare_branch_to_upstream(&repo, &b)?,
                }))
            })
            .transpose()?,
        Err(ref e) if e.code() == ErrorCode::UnbornBranch => None,
        Err(e) => return Err(e.into()),
    };

    // Only run log if enabled and the repo is not diverged
    let should_show_log = options.log
        && match &current_checkout {
            Some(CurrentCheckout::Branch(status)) => !status.is_diverged(),
            Some(CurrentCheckout::Detached { .. }) => true,
            None => false,
        };

    let recent_commits = if should_show_log {
        Some(read_recent_commits(&repo)?)
    } else {
        None
    };

    let statuses = repo.statuses(Some(&mut StatusOptions::new()))?;
    let is_workdir_dirty = !statuses.is_empty();
    let worktree_changes = if options.include_worktree_changes {
        format_short_statuses(&repo, &statuses)
    } else {
        Vec::new()
    };
    drop(statuses);

    Ok(OnDiskRepoStatus {
        current_checkout,
        is_workdir_dirty,
        repo,
        corresponding_spec_repo: spec_repo_status,
        path: path.to_path_buf(),
        recent_commits,
        layers: detect_layers(path)?,
        worktree_changes,
    })
}

pub fn compute_status(
    context: &ToolContext,
    options: StatusCalculatorOptions,
) -> YbResult<ComputedStatus> {
    StatusScan::new(context, options)?.finish()
}

fn discover_sources(sources_dir: &Path) -> YbResult<Vec<(PathBuf, Option<Repository>)>> {
    let sources_subdirs =
        match list_subdirectories_sorted(sources_dir).map_err(|e| e.downcast::<io::Error>()) {
            Ok(result) => result,
            Err(Ok(io_error)) if io_error.kind() == io::ErrorKind::NotFound => {
                // Don't make it an error for the sources directory to be missing
                vec![]
            }
            Err(Ok(io_error)) => {
                eyre::bail!("IO error while enumerating sources directory {}", io_error);
            }
            Err(Err(non_io_error)) => {
                eyre::bail!("error enumerating sources directory {}", non_io_error);
            }
        };

    let sources_subdirs_with_repo = sources_subdirs
        .into_iter()
        .map(|subdir| {
            let path = subdir.canonicalize().wrap_err_with(|| {
                format!("failed to resolve source directory {}", subdir.display())
            })?;
            // TODO: this throws out all errors from `discover`
            let repo = Repository::discover(&path).ok();
            Ok((path, repo))
        })
        .collect::<YbResult<Vec<_>>>()?;

    check_repository_workdirs_unique(
        sources_subdirs_with_repo
            .iter()
            .filter_map(|(_, repo)| repo.as_ref()),
    )?;

    Ok(sources_subdirs_with_repo)
}

pub(crate) struct StatusScan<'ctx> {
    active_spec: Option<&'ctx ActiveSpec>,
    build_dir: PathBuf,
    options: StatusCalculatorOptions,
    pending_sources: IntoIter<(PathBuf, Option<Repository>)>,
    source_dirs: Vec<ComputedStatusEntry>,
    unmatched_spec_repos: HashMap<String, SpecRepo>,
}

impl<'ctx> StatusScan<'ctx> {
    pub(crate) fn new(
        context: &'ctx ToolContext,
        options: StatusCalculatorOptions,
    ) -> YbResult<Self> {
        let active_spec_status = match context {
            ToolContext::Yb(yb_env) => yb_env.active_spec_status(),
            ToolContext::YoctoEnv(_) => None,
        };
        let active_spec = match active_spec_status {
            Some(ActiveSpecStatus::Active(spec)) => Some(spec),
            Some(ActiveSpecStatus::StreamsBroken(broken)) => {
                eyre::bail!(
                    "cannot calculate status while streams are broken: {}",
                    broken.keys().join(", ")
                );
            }
            None => None,
        };

        let sources = discover_sources(&context.sources_dir())?;
        let source_dirs = Vec::with_capacity(sources.len());
        let unmatched_spec_repos = active_spec
            .map(|active_spec| active_spec.spec.repos.clone())
            .unwrap_or_default();

        Ok(Self {
            active_spec,
            build_dir: context.build_dir(),
            options,
            pending_sources: sources.into_iter(),
            source_dirs,
            unmatched_spec_repos,
        })
    }

    pub(crate) fn remaining(&self) -> usize {
        self.pending_sources.len()
    }

    pub(crate) fn next_source_path(&self) -> Option<&Path> {
        self.pending_sources
            .as_slice()
            .first()
            .map(|(path, _)| path.as_path())
    }

    pub(crate) fn check_next(&mut self) -> YbResult<bool> {
        let Some((subdir, repo)) = self.pending_sources.next() else {
            return Ok(false);
        };

        let entry = match repo {
            Some(repo) => {
                let status = compute_repo_status(
                    repo,
                    &subdir,
                    &self.options,
                    &self.unmatched_spec_repos,
                )
                .wrap_err_with(|| format!("failed to check repository {}", subdir.display()))?;
                ComputedStatusEntry::OnDiskRepo(status)
            }
            None => ComputedStatusEntry::OnDiskNonRepo(OnDiskNonRepoStatus { path: subdir }),
        };

        if let Some(spec_repo) = entry.spec_repo() {
            self.unmatched_spec_repos.remove(&spec_repo.name);
        }

        self.source_dirs.push(entry);
        Ok(true)
    }

    pub(crate) fn finish(mut self) -> YbResult<ComputedStatus> {
        while self.check_next()? {}

        let missing_repos = self
            .unmatched_spec_repos
            .into_iter()
            .map(|(name, spec_repo)| MissingRepo { name, spec_repo })
            .collect();

        Ok(ComputedStatus {
            source_dirs: self.source_dirs,
            enabled_layers: read_bblayers(&self.build_dir)?,
            missing_repos,
            active_spec: self.active_spec.cloned(),
            bblayers_path: self.build_dir.join("conf").join("bblayers.conf"),
        })
    }
}
