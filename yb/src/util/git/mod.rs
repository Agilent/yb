// Some functions below (where noted) are from git2-rs which is dual-licensed MIT and Apache 2.0.
// Those portions are Copyright (c) 2014 Alex Crichton

use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::data_model::git::RemoteTrackingBranch;
use eyre::{WrapErr, eyre};
use git2::ErrorCode::NotFound;
use git2::{
    Branch, BranchType, ErrorCode, ObjectType, Remote, Repository, Revwalk, SubmoduleIgnore,
};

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

// Adapted from libgit2-rs
pub fn create_revwalk<'a>(repo: &'a Repository, commit: &str) -> YbResult<Revwalk<'a>> {
    let mut revwalk = repo.revwalk()?;
    let revspec = repo.revparse(commit)?;
    if revspec.mode().contains(git2::RevparseMode::SINGLE) {
        revwalk.push(revspec.from().unwrap().id())?;
    } else {
        let from = revspec.from().unwrap().id();
        let to = revspec.to().unwrap().id();
        revwalk.push(to)?;
        if revspec.mode().contains(git2::RevparseMode::MERGE_BASE) {
            let base = repo.merge_base(from, to)?;
            let o = repo.find_object(base, Some(ObjectType::Commit))?;
            revwalk.push(o.id())?;
        }
        revwalk.hide(from)?;
    }
    Ok(revwalk)
}

// Adapted from libgit2-rs
// This version of the output prefixes each path with two status columns and
// shows submodule status information.
pub fn format_short_statuses(repo: &Repository, statuses: &git2::Statuses) -> Vec<String> {
    let mut ret: Vec<_> = vec![];
    for entry in statuses
        .iter()
        .filter(|e| e.status() != git2::Status::CURRENT)
    {
        let mut istatus = match entry.status() {
            s if s.contains(git2::Status::INDEX_NEW) => 'A',
            s if s.contains(git2::Status::INDEX_MODIFIED) => 'M',
            s if s.contains(git2::Status::INDEX_DELETED) => 'D',
            s if s.contains(git2::Status::INDEX_RENAMED) => 'R',
            s if s.contains(git2::Status::INDEX_TYPECHANGE) => 'T',
            _ => ' ',
        };
        let mut wstatus = match entry.status() {
            s if s.contains(git2::Status::WT_NEW) => {
                if istatus == ' ' {
                    istatus = '?';
                }
                '?'
            }
            s if s.contains(git2::Status::WT_MODIFIED) => 'M',
            s if s.contains(git2::Status::WT_DELETED) => 'D',
            s if s.contains(git2::Status::WT_RENAMED) => 'R',
            s if s.contains(git2::Status::WT_TYPECHANGE) => 'T',
            _ => ' ',
        };

        if entry.status().contains(git2::Status::IGNORED) {
            istatus = '!';
            wstatus = '!';
        }
        if istatus == '?' && wstatus == '?' {
            continue;
        }
        let mut extra = "";

        // A commit in a tree is how submodules are stored, so let's go take a
        // look at its status.
        //
        // TODO: check for GIT_FILEMODE_COMMIT
        let status = entry.index_to_workdir().and_then(|diff| {
            let ignore = SubmoduleIgnore::Unspecified;
            diff.new_file()
                .path_bytes()
                .and_then(|s| std::str::from_utf8(s).ok())
                .and_then(|name| repo.submodule_status(name, ignore).ok())
        });
        if let Some(status) = status {
            if status.contains(git2::SubmoduleStatus::WD_MODIFIED) {
                extra = " (new commits)";
            } else if status.contains(git2::SubmoduleStatus::WD_INDEX_MODIFIED)
                || status.contains(git2::SubmoduleStatus::WD_WD_MODIFIED)
            {
                extra = " (modified content)";
            } else if status.contains(git2::SubmoduleStatus::WD_UNTRACKED) {
                extra = " (untracked content)";
            }
        }

        let (mut a, mut b, mut c) = (None, None, None);
        if let Some(diff) = entry.head_to_index() {
            a = diff.old_file().path();
            b = diff.new_file().path();
        }
        if let Some(diff) = entry.index_to_workdir() {
            a = a.or_else(|| diff.old_file().path());
            b = b.or_else(|| diff.old_file().path());
            c = diff.new_file().path();
        }

        match (istatus, wstatus) {
            ('R', 'R') => ret.push(format!(
                "\tRR {} {} {}{}",
                a.unwrap().display(),
                b.unwrap().display(),
                c.unwrap().display(),
                extra
            )),
            ('R', w) => ret.push(format!(
                "\tR{} {} {}{}",
                w,
                a.unwrap().display(),
                b.unwrap().display(),
                extra
            )),
            (i, 'R') => ret.push(format!(
                "\t{}R {} {}{}",
                i,
                a.unwrap().display(),
                c.unwrap().display(),
                extra
            )),
            (i, w) => ret.push(format!("\t{}{} {}{}", i, w, a.unwrap().display(), extra)),
        };
    }

    for entry in statuses
        .iter()
        .filter(|e| e.status() == git2::Status::WT_NEW)
    {
        ret.push(format!(
            "\t?? {}",
            entry
                .index_to_workdir()
                .unwrap()
                .old_file()
                .path()
                .unwrap()
                .display()
        ));
    }

    ret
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
