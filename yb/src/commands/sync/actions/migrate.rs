use std::path::PathBuf;

use eyre::WrapErr;
use git2::{Branch, ErrorCode, Repository};

use super::super::determine_local_branch_name_for_checkout;
use super::{CheckoutCommitSyncAction, CreateLocalTrackingBranchSyncAction, SyncAction};
use crate::data_model::git::{CurrentCheckout, RemoteTrackingBranch, UpstreamComparison};
use crate::data_model::status::{ObsoleteRemoteStatus, enumerate_repo_remotes};
use crate::errors::YbResult;
use crate::spec::RefSpecKind;
use crate::status_calculator::compare_branch_to_remote_tracking_branch;
use crate::util::git::{
    fetch_remote, get_current_local_branch, get_remote_name_for_current_branch, run_git,
};

#[derive(Debug)]
pub struct MigrateRepoSyncAction {
    repo_path: PathBuf,
    obsolete_remote_name: String,
    obsolete_url: String,
    target_url: String,
    target: RefSpecKind,
    checkout_pinned_commit: bool,
}

impl MigrateRepoSyncAction {
    pub fn new(
        repo_path: PathBuf,
        remote: &ObsoleteRemoteStatus,
        current_checkout: Option<&CurrentCheckout>,
    ) -> Self {
        let target = remote.spec_repo.refspec_kind();
        let checkout_pinned_commit = match &target {
            RefSpecKind::Commit(sha) => {
                !matches!(current_checkout, Some(CurrentCheckout::Detached { commit }) if commit == sha)
            }
            RefSpecKind::Branch(_) => false,
        };

        Self {
            repo_path,
            obsolete_remote_name: remote.matching_remote_name.clone(),
            obsolete_url: remote.obsolete_url.clone(),
            target_url: remote.spec_repo.url.clone(),
            target,
            checkout_pinned_commit,
        }
    }

    fn migrate(&self) -> YbResult<()> {
        let repo = Repository::open(&self.repo_path)?;
        let remotes = enumerate_repo_remotes(&repo)?;
        if remotes.get(&self.obsolete_remote_name) != Some(&self.obsolete_url) {
            eyre::bail!(
                "remote '{}' changed since sync was planned",
                self.obsolete_remote_name
            );
        }

        let remote_name = if let Some((name, _)) = remotes
            .iter()
            .filter(|(_, url)| **url == self.target_url)
            .min_by_key(|(name, _)| *name)
        {
            name.clone()
        } else {
            let name = std::iter::once("origin".to_string())
                .chain(std::iter::once("yb".to_string()))
                .chain((2..).map(|index| format!("yb-{index}")))
                .find(|name| !remotes.contains_key(name))
                .unwrap();
            run_git(
                "remote",
                &[
                    "add".as_ref(),
                    "--".as_ref(),
                    name.as_ref(),
                    self.target_url.as_ref(),
                ],
                Some(&self.repo_path),
            )?;

            name
        };

        match &self.target {
            RefSpecKind::Branch(branch_name) => {
                let target = RemoteTrackingBranch {
                    remote_name,
                    branch_name: branch_name.clone(),
                };
                self.checkout_branch(&repo, target)?;
            }
            RefSpecKind::Commit(sha) => {
                fetch_remote(&repo, &remote_name)?;
                if self.checkout_pinned_commit {
                    let revision = format!("{sha}^{{commit}}");
                    if run_git(
                        "cat-file",
                        &["-e".as_ref(), revision.as_ref()],
                        Some(&self.repo_path),
                    )
                    .is_err()
                    {
                        run_git(
                            "fetch",
                            &["--".as_ref(), remote_name.as_ref(), sha.as_ref()],
                            Some(&self.repo_path),
                        )?;
                    }
                    CheckoutCommitSyncAction::new(self.repo_path.clone(), sha.clone()).apply()?;
                } else {
                    let head = repo.head()?;
                    if head.is_branch() || head.peel_to_commit()?.id().to_string() != *sha {
                        eyre::bail!("the pinned checkout changed since sync was planned");
                    }
                }
            }
        }

        Ok(())
    }

    fn checkout_branch(&self, repo: &Repository, target: RemoteTrackingBranch) -> YbResult<()> {
        let target_ref = format!("refs/remotes/{}", target.to_string());
        let fetch_refspec = format!("+refs/heads/{}:{target_ref}", target.branch_name);
        run_git(
            "fetch",
            &[
                "--".as_ref(),
                target.remote_name.as_ref(),
                fetch_refspec.as_ref(),
            ],
            Some(&self.repo_path),
        )
        .wrap_err_with(|| {
            format!(
                "{} did not provide the spec branch '{}'",
                self.target_url, target.branch_name
            )
        })?;

        if get_remote_name_for_current_branch(repo)?.as_deref() == Some(&self.obsolete_remote_name)
            && let Some(branch) = get_current_local_branch(repo)?
        {
            let local_branch = branch
                .name()?
                .ok_or_else(|| eyre::eyre!("couldn't determine branch name"))?;
            let comparison =
                compare_branch_to_remote_tracking_branch(repo, local_branch.to_string(), &target)?;
            match comparison {
                UpstreamComparison::UpToDate => {}
                UpstreamComparison::Behind(_) => {
                    run_git(
                        "merge",
                        &["--ff-only".as_ref(), target_ref.as_ref()],
                        Some(&self.repo_path),
                    )?;
                }
                UpstreamComparison::Ahead(_)
                    if upstream_matches_target(repo, &branch, &target_ref)? => {}
                UpstreamComparison::Ahead(_) | UpstreamComparison::Diverged { .. } => {
                    eyre::bail!(
                        "branch '{local_branch}' contains commits absent from '{}' at {}",
                        target.branch_name,
                        self.target_url
                    );
                }
            }

            let upstream = format!("--set-upstream-to={target_ref}");
            run_git(
                "branch",
                &[upstream.as_ref(), "--".as_ref(), local_branch.as_ref()],
                Some(&self.repo_path),
            )?;
        } else {
            match repo.head() {
                Ok(head) if !head.is_branch() => {
                    let commit = head.peel_to_commit()?.id();
                    let target_commit = repo.refname_to_id(&target_ref)?;
                    if commit != target_commit
                        && !repo.graph_descendant_of(target_commit, commit)?
                    {
                        eyre::bail!(
                            "detached HEAD at {commit} contains commits absent from {target_ref}"
                        );
                    }
                }
                Err(err) if err.code() != ErrorCode::UnbornBranch => return Err(err.into()),
                _ => {}
            }

            let local_branch = determine_local_branch_name_for_checkout(repo, &target.branch_name)?;
            CreateLocalTrackingBranchSyncAction::new(self.repo_path.clone(), local_branch, target)
                .apply()?;
        }

        Ok(())
    }
}

fn upstream_matches_target(
    repo: &Repository,
    branch: &Branch<'_>,
    target_ref: &str,
) -> YbResult<bool> {
    match branch.upstream() {
        Ok(upstream) => {
            Ok(upstream.get().resolve()?.target() == Some(repo.refname_to_id(target_ref)?))
        }
        Err(err) if err.code() == ErrorCode::NotFound => Ok(false),
        Err(err) => Err(err.into()),
    }
}

impl SyncAction for MigrateRepoSyncAction {
    fn is_force_required(&self) -> bool {
        self.checkout_pinned_commit
    }

    fn apply(&self) -> YbResult<()> {
        self.migrate().wrap_err_with(|| {
            format!(
                "failed to move {} to {}",
                self.repo_path.display(),
                self.target_url
            )
        })
    }
}
