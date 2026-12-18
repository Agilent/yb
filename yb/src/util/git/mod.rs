use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::data_model::git::{LocalTrackingBranch, RemoteTrackingBranch};
use eyre::{WrapErr, eyre};
use git2::{Branch, BranchType, ErrorCode, Repository};
use itertools::Itertools;

use crate::errors::YbResult;

pub(crate) fn run_git(
    subcommand: &str,
    args: &[&OsStr],
    workdir: Option<&Path>,
) -> YbResult<Vec<u8>> {
    let mut cmd = Command::new("git");
    cmd.arg(subcommand)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0");
    if subcommand == "status" {
        // Avoid writing the index when gathering status for a dry run.
        cmd.env("GIT_OPTIONAL_LOCKS", "0");
    }
    if let Some(workdir) = workdir {
        cmd.current_dir(workdir);
    }

    let output = cmd
        .output()
        .wrap_err_with(|| format!("failed to run git {subcommand}"))?;
    if !output.status.success() {
        eyre::bail!(
            "git {subcommand} failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim_end()
        );
    }

    Ok(output.stdout)
}

pub(crate) fn get_remote_fetch_url(
    repo: &Repository,
    remote_name: &str,
) -> YbResult<Option<String>> {
    let workdir = repo.workdir().unwrap_or_else(|| repo.path());
    let output = run_git(
        "remote",
        &["get-url".as_ref(), "--".as_ref(), remote_name.as_ref()],
        Some(workdir),
    )?;
    let url = output.strip_suffix(b"\n").unwrap_or(&output);

    Ok(std::str::from_utf8(url)
        .ok()
        .filter(|url| !url.is_empty())
        .map(str::to_owned))
}

pub(crate) fn fetch_remote(repo: &Repository, remote_name: &str) -> YbResult<()> {
    let workdir = repo
        .workdir()
        .ok_or_else(|| eyre!("bare repositories not supported"))?;
    run_git(
        "fetch",
        &["--".as_ref(), remote_name.as_ref()],
        Some(workdir),
    )?;

    Ok(())
}

pub fn get_current_local_branch(repo: &Repository) -> YbResult<Option<Branch<'_>>> {
    match repo.head() {
        Ok(head) => Ok(Some(Branch::wrap(head))),
        Err(ref e) if e.code() == ErrorCode::UnbornBranch /*|| e.code() == ErrorCode::NotFound*/ => {
            Ok(None)
        }
        Err(e) => Err(e.into()),
    }
}

pub fn get_current_local_branch_name(repo: &Repository) -> YbResult<Option<String>> {
    let Some(branch) = get_current_local_branch(repo)? else {
        return Ok(None);
    };

    Ok(Some(
        branch
            .name()?
            .ok_or_else(|| eyre!("couldn't determine shorthand"))?
            .to_string(),
    ))
}

pub(crate) fn list_local_tracking_branches(
    repo: &Repository,
    local_refs: &str,
) -> YbResult<Vec<LocalTrackingBranch>> {
    let workdir = repo.workdir().unwrap_or_else(|| repo.path());
    let output = run_git(
        "for-each-ref",
        &[
            "--format=%(refname:lstrip=2)%09%(upstream)%09%(upstream:remotename)".as_ref(),
            local_refs.as_ref(),
        ],
        Some(workdir),
    )?;

    let mut branches = Vec::new();
    for line in std::str::from_utf8(&output)?.lines() {
        let (branch_name, upstream, remote_name) = line
            .split('\t')
            .collect_tuple()
            .ok_or_else(|| eyre!("unexpected git for-each-ref output"))?;

        let remote_prefix = format!("refs/remotes/{remote_name}/");
        if let Some(upstream_branch_name) = upstream.strip_prefix(&remote_prefix) {
            branches.push(LocalTrackingBranch {
                branch_name: branch_name.to_string(),
                remote_tracking_branch: RemoteTrackingBranch {
                    remote_name: remote_name.to_string(),
                    branch_name: upstream_branch_name.to_string(),
                },
            });
        }
    }

    Ok(branches)
}

pub(crate) fn remote_tracking_branch_exists(
    repo: &Repository,
    branch: &RemoteTrackingBranch,
) -> YbResult<bool> {
    let upstream_ref = format!("refs/remotes/{}", branch.to_string());
    match repo.refname_to_id(&upstream_ref) {
        Ok(_) => Ok(true),
        Err(err) if err.code() == ErrorCode::NotFound => Ok(false),
        Err(err) => Err(err.into()),
    }
}

pub fn get_remote_name_for_current_branch(repo: &Repository) -> YbResult<Option<String>> {
    let Some(branch) = get_current_local_branch(repo)? else {
        return Ok(None);
    };

    if !branch.get().is_branch() {
        return Ok(None);
    }

    // Repository::branch_upstream_remote needs the 'refs/heads/blah'
    let branch_ref_name = branch
        .into_reference()
        .name()
        .map_err(|_| eyre!("branch has no name"))?
        .to_string();

    match repo.branch_upstream_remote(&branch_ref_name) {
        Err(ref e) if e.code() == ErrorCode::NotFound => Ok(None),
        Ok(name) => {
            let name = name
                .as_str()
                .map_err(|_| eyre!("couldn't get remote name from reference"))?;
            Ok((name != ".").then(|| name.to_string()))
        }
        Err(e) => Err(e.into()),
    }
}

pub fn check_repository_workdirs_unique<'a, I>(repos: I) -> YbResult<()>
where
    I: Iterator<Item = &'a Repository>,
{
    let mut workdir_to_repo: HashMap<PathBuf, Vec<&Repository>> = HashMap::new();
    for repo in repos {
        let workdir = repo
            .workdir()
            .ok_or_else(|| eyre!("bare repositories not supported"))?;
        let r = workdir_to_repo.entry(PathBuf::from(workdir)).or_default();
        r.push(repo);
    }

    for (workdir, workdir_repos) in workdir_to_repo {
        if workdir_repos.len() > 1 {
            return Err(eyre::eyre!(
                "multiple layer repositories are rooted at git workdir {}",
                workdir.display()
            ));
        }
    }

    Ok(())
}

pub fn local_branch_exists(repo: &Repository, local_branch_name: &str) -> YbResult<bool> {
    match repo.find_branch(local_branch_name, BranchType::Local) {
        Ok(_) => Ok(true),
        Err(err) if err.code() == ErrorCode::NotFound => Ok(false),
        Err(err) => Err(err.into()),
    }
}
