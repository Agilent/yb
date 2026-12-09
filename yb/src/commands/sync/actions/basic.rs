use eyre::Context;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use crate::commands::sync::actions::SyncAction;
use crate::data_model::git::RemoteTrackingBranch;
use crate::errors::YbResult;
use crate::spec::{RefSpecKind, SpecRepo};

#[derive(Debug)]
pub struct ResetGitWorkdirSyncAction {
    repo_path: PathBuf,
}

impl ResetGitWorkdirSyncAction {
    pub fn new(repo_path: PathBuf) -> Self {
        Self { repo_path }
    }
}

impl SyncAction for ResetGitWorkdirSyncAction {
    fn is_force_required(&self) -> bool {
        true
    }

    fn apply(&self) -> YbResult<()> {
        Command::new("git")
            .arg("reset")
            .arg("--hard")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .current_dir(&self.repo_path)
            .output()?;
        Ok(())
    }
}

#[derive(Debug)]
pub struct CheckoutBranchSyncAction {
    repo_path: PathBuf,
    branch_name: String,
}

impl CheckoutBranchSyncAction {
    pub fn new(repo_path: PathBuf, branch_name: String) -> Self {
        Self {
            repo_path,
            branch_name,
        }
    }
}

impl SyncAction for CheckoutBranchSyncAction {
    fn is_force_required(&self) -> bool {
        false
    }

    fn apply(&self) -> YbResult<()> {
        Command::new("git")
            .arg("checkout")
            .arg(&self.branch_name)
            //.stdout(Stdio::null())
            //.stderr(Stdio::null())
            .current_dir(&self.repo_path)
            .output()?;

        Ok(())
    }
}

#[derive(Debug)]
pub struct CheckoutCommitSyncAction {
    repo_path: PathBuf,
    commit_sha: String,
}

impl CheckoutCommitSyncAction {
    pub fn new(repo_path: PathBuf, commit_sha: String) -> Self {
        Self {
            repo_path,
            commit_sha,
        }
    }
}

impl SyncAction for CheckoutCommitSyncAction {
    fn is_force_required(&self) -> bool {
        // A commit pin is always a hard move to an exact commit, never a fast-forward.
        true
    }

    fn apply(&self) -> YbResult<()> {
        Command::new("git")
            .arg("checkout")
            .arg("--detach")
            .arg(&self.commit_sha)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .current_dir(&self.repo_path)
            .output()?;

        Ok(())
    }
}

#[derive(Debug)]
pub struct FastForwardPullSyncAction {
    repo_path: PathBuf,
    // TODO number of commits?
}

impl FastForwardPullSyncAction {
    pub fn new(repo_path: PathBuf) -> Self {
        Self { repo_path }
    }
}

impl SyncAction for FastForwardPullSyncAction {
    fn is_force_required(&self) -> bool {
        false
    }

    fn apply(&self) -> YbResult<()> {
        Command::new("git")
            .arg("pull")
            .arg("--ff-only")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .current_dir(&self.repo_path)
            .output()?;
        Ok(())
    }
}

#[derive(Debug)]
pub struct CreateLocalTrackingBranchSyncAction {
    repo_path: PathBuf,
    local_branch_name: String,
    remote_tracking_branch: RemoteTrackingBranch,
}

impl CreateLocalTrackingBranchSyncAction {
    pub fn new(
        repo_path: PathBuf,
        local_branch_name: String,
        remote_tracking_branch: RemoteTrackingBranch,
    ) -> Self {
        Self {
            repo_path,
            local_branch_name,
            remote_tracking_branch,
        }
    }
}

impl SyncAction for CreateLocalTrackingBranchSyncAction {
    fn is_force_required(&self) -> bool {
        false
    }

    fn apply(&self) -> YbResult<()> {
        Command::new("git")
            .arg("checkout")
            .arg("-b")
            .arg(&self.local_branch_name)
            .arg("--track")
            .arg(self.remote_tracking_branch.to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .current_dir(&self.repo_path)
            .output()?;
        Ok(())
    }
}

#[derive(Debug)]
pub struct CloneRepoSyncAction {
    dest_repo_path: PathBuf,
    spec_repo: SpecRepo,
}

impl CloneRepoSyncAction {
    pub fn new(dest_repo_path: PathBuf, spec_repo: SpecRepo) -> Self {
        Self {
            dest_repo_path,
            spec_repo,
        }
    }
}

impl SyncAction for CloneRepoSyncAction {
    fn is_force_required(&self) -> bool {
        false
    }

    fn apply(&self) -> YbResult<()> {
        let output = Command::new("git")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes")
            .args(["clone", "--"])
            .arg(&self.spec_repo.url)
            .arg(&self.dest_repo_path)
            .output()
            .wrap_err("failed to run git clone")?;

        if !output.status.success() {
            eyre::bail!(
                "git clone failed ({}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim_end()
            );
        }

        let mut checkout_cmd = assert_cmd::Command::new("git");
        checkout_cmd
            .current_dir(&self.dest_repo_path)
            .arg("checkout");
        if matches!(self.spec_repo.refspec_kind(), RefSpecKind::Commit(_)) {
            // Be explicit about detaching, rather than relying on git's implicit
            // detached-HEAD behavior (and its accompanying advice text).
            checkout_cmd.arg("--detach");
        }
        checkout_cmd.arg(&self.spec_repo.refspec).assert().success();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use git2::{Repository, RepositoryInitOptions, Signature};

    use crate::commands::sync::actions::{CloneRepoSyncAction, SyncAction};
    use crate::spec::SpecRepo;
    use crate::util::debug_temp_dir::DebugTempDir;

    fn fixture_spec(root: &Path) -> SpecRepo {
        let origin = root.join("origin");
        let repo =
            Repository::init_opts(&origin, RepositoryInitOptions::new().initial_head("main"))
                .unwrap();
        let signature = Signature::now("yb tests", "yb-tests@example.invalid").unwrap();
        let tree = repo
            .find_tree(repo.treebuilder(None).unwrap().write().unwrap())
            .unwrap();
        let initial = repo
            .commit(Some("HEAD"), &signature, &signature, "Initial", &tree, &[])
            .unwrap();
        let initial = repo.find_commit(initial).unwrap();
        repo.branch("release", &initial, false).unwrap();
        repo.commit(
            Some("HEAD"),
            &signature,
            &signature,
            "Advance main",
            &tree,
            &[&initial],
        )
        .unwrap();

        SpecRepo {
            name: "layer".to_string(),
            url: origin.to_str().unwrap().to_string(),
            refspec: "release".to_string(),
            extra_remotes: Default::default(),
            obsolete_remotes: Default::default(),
            layers: None,
        }
    }

    #[test]
    fn clone_action_checks_out_correct_refspec() {
        let dir = DebugTempDir::new().unwrap();
        let checkout = dir.path().join("checkout");
        CloneRepoSyncAction::new(checkout.clone(), fixture_spec(dir.path()))
            .apply()
            .unwrap();

        let repo = Repository::open(checkout).unwrap();
        assert_eq!(repo.head().unwrap().shorthand().unwrap(), "release");
    }

    #[test]
    fn clone_action_checks_out_correct_commit_pin() {
        let dir = DebugTempDir::new().unwrap();
        let checkout = dir.path().join("checkout");
        let mut spec = fixture_spec(dir.path());
        let origin = Repository::open(&spec.url).unwrap();
        let pinned = origin.refname_to_id("refs/heads/release").unwrap();
        spec.refspec = pinned.to_string();

        CloneRepoSyncAction::new(checkout.clone(), spec)
            .apply()
            .unwrap();

        let repo = Repository::open(checkout).unwrap();
        assert_eq!(repo.head().unwrap().target(), Some(pinned));
        assert!(repo.head_detached().unwrap());
    }
}
