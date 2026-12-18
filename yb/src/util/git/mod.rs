use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::data_model::git::RemoteTrackingBranch;
use eyre::{WrapErr, eyre};
use git2::ErrorCode::NotFound;
use git2::{Branch, BranchType, ErrorCode, Remote, Repository};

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

pub(crate) fn fetch_remote(repo: &Repository, remote: &Remote<'_>) -> YbResult<()> {
    let workdir = repo
        .workdir()
        .ok_or_else(|| eyre!("bare repositories not supported"))?;
    let remote_name = remote.name()?.ok_or_else(|| eyre!("remote has no name"))?;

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

pub fn get_remote_tracking_branch_for_current_local_branch(
    repo: &Repository,
) -> YbResult<Option<RemoteTrackingBranch>> {
    let Some(local_branch) = get_current_local_branch(repo)? else {
        return Ok(None);
    };

    get_remote_tracking_branch(&local_branch)
}

pub fn get_remote_tracking_branch(branch: &Branch) -> YbResult<Option<RemoteTrackingBranch>> {
    match branch.upstream() {
        Ok(upstream_branch) => {
            let tracking_branch_name = upstream_branch.name()?.unwrap().to_string();
            let tracking_branch_parts = tracking_branch_name.split_once('/').unwrap();
            Ok(Some(RemoteTrackingBranch {
                remote_name: tracking_branch_parts.0.to_string(),
                branch_name: tracking_branch_parts.1.to_string(),
            }))
        }
        Err(err) if err.code() == NotFound => Ok(None),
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
        Ok(name) => Ok(Some(
            name.as_str()
                .map_err(|_| eyre!("couldn't get branch name from reference"))?
                .to_string(),
        )),
        Err(e) => Err(e.into()),
    }
}

pub fn get_remote_for_current_branch(repo: &Repository) -> YbResult<Option<Remote<'_>>> {
    get_remote_name_for_current_branch(repo)?
        .map(|n| repo.find_remote(&n))
        .transpose()
        .map_err(|e| e.into())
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
