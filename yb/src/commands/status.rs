use std::io::{self, Write};

use async_trait::async_trait;
use console::{Emoji, Style};
use indicatif::MultiProgress;

use crate::Config;
use crate::commands::SubcommandRunner;
use crate::core::tool_context::{ToolContext, require_tool_context};
use crate::data_model::git::{BranchStatus, CurrentCheckout, UpstreamComparison};
use crate::data_model::status::{
    ComputedStatus, ComputedStatusEntry, CorrespondingSpecRepoStatus, OnDiskRepoStatus,
    RemoteMatchStatus, RemoteMatchTarget,
};
use crate::errors::YbResult;
use crate::status_calculator::StatusCalculatorOptions;
use crate::ui_ops::check_broken_streams::ui_op_check_broken_streams;
use crate::ui_ops::compute_status::ui_op_compute_status;
use crate::ui_ops::update_stream::ui_op_update_stream;

#[derive(Debug, clap::Parser)]
pub struct StatusCommand {
    /// Don't run 'git fetch' on source dirs
    #[clap(name = "no-fetch", short, long)]
    flag_no_fetch: bool,

    /// Show the most recent 5 'git log' entries
    #[clap(name = "log", short, long)]
    flag_log: bool,

    /// Exclude from the output source dirs for which no differences/suggestions are detected
    #[clap(name = "skip-unremarkable", short, long)]
    skip_unremarkable: bool,
}

#[async_trait]
impl SubcommandRunner for StatusCommand {
    async fn run(&self, config: &mut Config, mp: &MultiProgress) -> YbResult<()> {
        let mut context = require_tool_context(config)?;
        if let ToolContext::Yb(yb_env) = &mut context {
            ui_op_check_broken_streams(yb_env, mp)?;
            ui_op_update_stream(yb_env, mp)?;
        }

        let options = StatusCalculatorOptions {
            no_fetch: self.flag_no_fetch,
            log: self.flag_log,
            include_worktree_changes: !config.porcelain,
        };
        let status = ui_op_compute_status(&context, options, mp)?;

        let mut out = io::stdout().lock();
        if config.porcelain {
            serde_json::to_writer_pretty(&mut out, &status)?;
            writeln!(out)?;
        } else {
            render_status(&mut out, &status, self.skip_unremarkable)?;
        }

        Ok(())
    }
}

fn render_status(
    out: &mut impl Write,
    status: &ComputedStatus,
    skip_unremarkable: bool,
) -> io::Result<()> {
    for entry in &status.source_dirs {
        let path = entry.path();
        let dirname = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy();

        match entry {
            ComputedStatusEntry::OnDiskRepo(repo) => {
                render_repo(out, &dirname, repo, skip_unremarkable)?;
            }
            ComputedStatusEntry::OnDiskNonRepo(_) => {
                writeln!(out, "\n{}:", Style::new().blue().bold().apply_to(dirname))?;
            }
        }
    }

    if !status.missing_repos.is_empty() {
        writeln!(
            out,
            "\n==> {} <==",
            Style::from_dotted_str("red.on_white.bold").apply_to("missing repositories detected!")
        )?;

        for missing in &status.missing_repos {
            writeln!(
                out,
                "{}: {}, remote: {}",
                Style::new().bold().apply_to("missing repo"),
                missing.name,
                missing.spec_repo.url
            )?;
        }
    }

    Ok(())
}

fn render_repo(
    out: &mut impl Write,
    dirname: &str,
    repo: &OnDiskRepoStatus,
    skip_unremarkable: bool,
) -> io::Result<()> {
    let upstream = repo
        .current_checkout
        .as_ref()
        .and_then(CurrentCheckout::as_branch_status)
        .and_then(format_upstream_status_message);
    let spec_mismatch = repo
        .corresponding_spec_repo
        .as_ref()
        .filter(|status| match status {
            CorrespondingSpecRepoStatus::RemoteMatch(_) => !repo.is_synced_to_spec(),
            CorrespondingSpecRepoStatus::ObsoleteRemote(remote) => {
                remote.is_tracked_by_current_branch
            }
        });

    let heading_style = if repo.is_workdir_dirty || spec_mismatch.is_some() {
        Some(Style::new().red().bold())
    } else {
        upstream.as_ref().and_then(|status| status.style.clone())
    };

    if skip_unremarkable && heading_style.is_none() {
        return Ok(());
    }

    let heading_style = heading_style.unwrap_or_else(|| Style::new().blue().bold());
    writeln!(out, "\n{}:", heading_style.apply_to(dirname))?;

    match &repo.current_checkout {
        Some(CurrentCheckout::Branch(branch)) => {
            writeln!(out, "    on branch '{}'", branch.local_branch_name)?;
        }
        Some(CurrentCheckout::Detached { commit }) => {
            let commit = short_sha(commit);
            writeln!(out, "    detached at '{commit}'")?;
            writeln!(out, "    pinned at '{commit}'")?;
        }
        None => writeln!(out, "    no branch")?,
    }

    if let Some(upstream) = upstream {
        writeln!(out, "    {}", upstream.message)?;
    }

    match spec_mismatch {
        Some(CorrespondingSpecRepoStatus::RemoteMatch(remote_match)) => {
            render_spec_mismatch(out, remote_match)?;
        }
        Some(CorrespondingSpecRepoStatus::ObsoleteRemote(remote)) => {
            let red = Style::new().red();
            writeln!(
                out,
                "    {}",
                red.apply_to(format!(
                    "the current branch tracks remote '{}' with obsolete URL '{}'",
                    remote.matching_remote_name, remote.obsolete_url
                ))
            )?;
            writeln!(
                out,
                "    {}",
                red.apply_to(format!(
                    "the active spec expects '{}' for '{}'",
                    remote.spec_repo.url, remote.spec_repo.name
                ))
            )?;
        }
        None => {}
    }

    for commit in repo.recent_commits.iter().flatten() {
        let short_id = Style::new().yellow().apply_to(&commit.short_id);
        writeln!(out, "    {short_id} {}", commit.subject)?;
    }

    let red = Style::new().red();
    for change in &repo.worktree_changes {
        writeln!(out, "    {}", red.apply_to(change))?;
    }

    Ok(())
}

fn render_spec_mismatch(out: &mut impl Write, remote_match: &RemoteMatchStatus) -> io::Result<()> {
    let red = Style::new().red();
    match &remote_match.target {
        RemoteMatchTarget::Branch(remote_tracking_branch) => {
            let branches = &remote_match.local_branches_tracking_remote;
            let branch = remote_tracking_branch.to_string();
            let suffix = if branches.is_empty() {
                ""
            } else {
                ", such as:"
            };
            writeln!(
                out,
                "    {}",
                red.apply_to(format!("should be on a branch tracking '{branch}'{suffix}"))
            )?;

            for branch in branches {
                writeln!(
                    out,
                    "        {}",
                    red.apply_to(&branch.local_tracking_branch.branch_name)
                )?;
            }

            Ok(())
        }
        RemoteMatchTarget::Commit(sha) => writeln!(
            out,
            "    {}",
            red.apply_to(format!(
                "should be checked out at pinned commit '{}'",
                short_sha(sha)
            ))
        ),
    }
}

struct UpstreamStatusMessage {
    message: String,
    style: Option<Style>,
}

/// Shortened form of a full commit hash, for compact display.
fn short_sha(sha: &str) -> &str {
    &sha[..sha.len().min(8)]
}

fn format_upstream_status_message(branch_status: &BranchStatus) -> Option<UpstreamStatusMessage> {
    let status = branch_status.upstream_branch_status.as_ref()?;
    let branch = status.remote_tracking_branch.to_string();
    let behind_symbol = Style::new().bold().yellow().apply_to(Emoji("↙", ""));
    let ahead_symbol = Style::from_dotted_str("bold.bright.magenta").apply_to(Emoji("↗", ""));

    let (message, style) = match status.upstream_comparison {
        UpstreamComparison::Diverged { behind, ahead } => {
            let style = Style::new().red().bold();
            let diverged = style.apply_to("diverged");
            (
                format!(
                    "{diverged}: {behind_symbol} {behind} commits behind '{branch}', {ahead_symbol} {ahead} ahead"
                ),
                Some(style),
            )
        }
        UpstreamComparison::Behind(behind) => (
            format!("{behind_symbol} {behind} commits behind '{branch}'"),
            Some(Style::new().yellow().bold()),
        ),
        UpstreamComparison::Ahead(ahead) => (
            format!("{ahead_symbol} {ahead} commits ahead of '{branch}'"),
            Some(Style::from_dotted_str("magenta.bright.bold")),
        ),
        UpstreamComparison::UpToDate => (format!("up to date with '{branch}'"), None),
    };

    Some(UpstreamStatusMessage { message, style })
}
