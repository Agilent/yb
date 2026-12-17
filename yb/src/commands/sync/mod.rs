use std::fmt::Debug;

use async_trait::async_trait;

use git2::Repository;
use indicatif::{MultiProgress, ProgressBar, ProgressStyle};

use crate::commands::SubcommandRunner;
use crate::commands::sync::actions::{
    BBLayersEditAction, CheckoutBranchSyncAction, CheckoutCommitSyncAction, CloneRepoSyncAction,
    CreateLocalTrackingBranchSyncAction, FastForwardPullSyncAction, MigrateRepoSyncAction,
    ModifyBBLayersConfSyncAction, ResetGitWorkdirSyncAction, SyncAction,
};
use crate::config::Config;
use crate::core::tool_context::{ToolContext, require_yb_env};
use crate::data_model::git::{UpstreamComparison, determine_optimal_checkout_branch};
use crate::data_model::status::{
    ComputedStatusEntry, CorrespondingSpecRepoStatus, RemoteMatchTarget,
};
use crate::errors::YbResult;
use crate::ui_ops::check_broken_streams::ui_op_check_broken_streams;
use crate::ui_ops::compute_status::ui_op_compute_status;
use crate::ui_ops::update_stream::ui_op_update_stream;
use crate::util::git;
use crate::util::indicatif::MultiProgressHelpers;

mod actions;

/// Analyze the yb environment and determine what needs to be done so that it matches the active spec.
///
/// By default no changes are applied. Pass the --apply/-a flag to make changes.
#[derive(Debug, clap::Parser)]
pub struct SyncCommand {
    #[clap(long, short)]
    apply: bool,

    #[clap(long, short)]
    force: bool,

    #[clap(long, short)]
    exact: bool,
}

#[async_trait]
impl SubcommandRunner for SyncCommand {
    async fn run(&self, config: &mut Config, mp: &MultiProgress) -> YbResult<()> {
        let mut yb_env = require_yb_env(config)?;
        ui_op_check_broken_streams(&mut yb_env, mp)?;

        if yb_env.active_spec_status().is_none() {
            eyre::bail!("cannot sync unless a spec is active - see the 'yb activate' command");
        }

        ui_op_update_stream(&mut yb_env, mp)?;
        let context = ToolContext::Yb(yb_env);

        if self.apply {
            mp.note("gathering status\n\n");
        } else {
            mp.warn("gathering status only - will not modify environment (pass the -a flag to apply changes)\n\n");
        }

        let status = ui_op_compute_status(&context, Default::default(), mp)?;

        let mut sync_actions: Vec<Box<dyn SyncAction>> = vec![];

        for status_data in status.source_dirs.iter() {
            let subdir = status_data.path();

            if let ComputedStatusEntry::OnDiskRepo(status_data) = status_data {
                match &status_data.corresponding_spec_repo {
                    Some(corresponding_spec_repo_status) => match &corresponding_spec_repo_status {
                        CorrespondingSpecRepoStatus::RemoteMatch(remote_match) => {
                            if status_data.is_workdir_dirty {
                                sync_actions.push(Box::new(ResetGitWorkdirSyncAction::new(
                                    status_data.path.clone(),
                                )));
                            }

                            match &remote_match.target {
                                RemoteMatchTarget::Branch(remote_tracking_branch) => {
                                    if status_data.is_synced_to_spec() {
                                        let upstream_comparison = status_data
                                            .current_checkout
                                            .as_ref()
                                            // TODO: unwrap is ok because `is_synced_to_spec` returned true,
                                            //  but maybe cleaner way to do this?
                                            .unwrap()
                                            .as_branch_status()
                                            .unwrap()
                                            .upstream_branch_status
                                            .as_ref()
                                            .unwrap()
                                            .upstream_comparison;
                                        match upstream_comparison {
                                            UpstreamComparison::UpToDate => {}
                                            UpstreamComparison::Behind(_) => {
                                                sync_actions.push(Box::new(
                                                    FastForwardPullSyncAction::new(
                                                        status_data.path.clone(),
                                                    ),
                                                ));
                                            }
                                            UpstreamComparison::Ahead(_) => {
                                                mp.warn(format!(
                                                    "{} is ahead of '{}'. Keeping local commits.",
                                                    status_data.path.display(),
                                                    remote_tracking_branch.to_string()
                                                ));
                                            }
                                            UpstreamComparison::Diverged { .. } => unimplemented!(),
                                        }
                                    } else if remote_match.local_branches_tracking_remote.is_empty()
                                    {
                                        let new_local_branch_name =
                                            determine_local_branch_name_for_checkout(
                                                &status_data.repo,
                                                &remote_tracking_branch.branch_name,
                                            )?;

                                        sync_actions.push(Box::new(
                                            CreateLocalTrackingBranchSyncAction::new(
                                                status_data.path.clone(),
                                                new_local_branch_name.clone(),
                                                remote_tracking_branch.clone(),
                                            ),
                                        ));

                                        sync_actions.push(Box::new(CheckoutBranchSyncAction::new(
                                            status_data.path.clone(),
                                            new_local_branch_name.clone(),
                                        )));

                                        sync_actions.push(Box::new(
                                            FastForwardPullSyncAction::new(
                                                status_data.path.clone(),
                                            ),
                                        ));
                                    } else {
                                        let optimal_branch = determine_optimal_checkout_branch(
                                            &remote_match.local_branches_tracking_remote,
                                        )
                                        .unwrap();

                                        sync_actions.push(Box::new(CheckoutBranchSyncAction::new(
                                            status_data.path.clone(),
                                            optimal_branch
                                                .local_tracking_branch
                                                .branch_name
                                                .clone(),
                                        )));

                                        match optimal_branch.upstream_comparison {
                                            UpstreamComparison::UpToDate => {}
                                            UpstreamComparison::Behind(_) => {
                                                sync_actions.push(Box::new(
                                                    FastForwardPullSyncAction::new(
                                                        status_data.path.clone(),
                                                    ),
                                                ));
                                            }
                                            UpstreamComparison::Ahead(_ahead) => {
                                                // TODO: suggest pushing changes?
                                            }
                                            UpstreamComparison::Diverged { .. } => unimplemented!(),
                                        }
                                    }
                                }
                                RemoteMatchTarget::Commit(target_sha) => {
                                    if !status_data.is_synced_to_spec() {
                                        sync_actions.push(Box::new(CheckoutCommitSyncAction::new(
                                            status_data.path.clone(),
                                            target_sha.clone(),
                                        )));
                                    }
                                }
                            }
                        }
                        CorrespondingSpecRepoStatus::ObsoleteRemote(remote) => {
                            sync_actions.push(Box::new(MigrateRepoSyncAction::new(
                                subdir.clone(),
                                remote,
                                status_data.current_checkout.as_ref(),
                            )));
                        }
                    },
                    None => println!("skipped {:?}", subdir),
                }
            }
        }

        for repo in &status.missing_repos {
            let dest = context.sources_dir().join(repo.name.clone());
            sync_actions.push(Box::new(CloneRepoSyncAction::new(
                dest.clone(),
                repo.spec_repo.clone(),
            )));

            // TODO add action to temporary clone the repo and precheck that the expected layers
            //  actually exist?
            if let Some(layers) = repo.spec_repo.resolved_layers(dest) {
                for layer in layers {
                    sync_actions.push(Box::new(ModifyBBLayersConfSyncAction::new(
                        layer.path,
                        status.bblayers_path.clone(),
                        BBLayersEditAction::AddLayer,
                    )));
                }
            }
        }

        // This doesn't include layers for missing spec repos - that is handled above
        for layer in status.missing_bblayers_layers_for_extant_spec_repos() {
            sync_actions.push(Box::new(ModifyBBLayersConfSyncAction::new(
                layer.path,
                status.bblayers_path.clone(),
                BBLayersEditAction::AddLayer,
            )));
        }

        if self.exact {
            for layer in status.extraneous_bblayers_layers() {
                sync_actions.push(Box::new(ModifyBBLayersConfSyncAction::new(
                    layer.path,
                    status.bblayers_path.clone(),
                    BBLayersEditAction::RemoveLayer,
                )));
            }

            // TODO workspace layer
        }

        // TODO backup bblayers.conf before apply

        println!("actions: {sync_actions:#?}");

        if self.apply {
            if sync_actions.iter().any(|action| action.is_force_required()) && !self.force {
                eyre::bail!("need to pass --force flag to apply one or more actions");
            }

            println!();
            let progress = mp.add(
                ProgressBar::new(sync_actions.len() as u64).with_style(
                    ProgressStyle::with_template("{msg} [{wide_bar}] {pos}/{len}")
                        .unwrap()
                        .progress_chars("##-"),
                ),
            );
            progress.set_message("applying actions");

            for action in sync_actions {
                action.apply()?;
                progress.inc(1);
            }
        } else if !sync_actions.is_empty() {
            mp.warn("none of these changes have been applied - re-run with -a to apply")
        }

        Ok(())
    }
}

fn determine_local_branch_name_for_checkout(
    repo: &Repository,
    local_branch_name: &str,
) -> YbResult<String> {
    if !git::local_branch_exists(repo, local_branch_name)? {
        return Ok(local_branch_name.to_string());
    }

    for i in 2.. {
        let next_try = format!("{local_branch_name}-{i}");
        if !git::local_branch_exists(repo, &next_try)? {
            return Ok(next_try);
        }
    }

    unreachable!()
}
