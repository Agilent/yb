use async_trait::async_trait;
use self_update::cargo_crate_version;

use indicatif::MultiProgress;

use crate::Config;
use crate::commands::SubcommandRunner;
use crate::errors::YbResult;
use crate::util::indicatif::MultiProgressHelpers;

/// Automatically download the latest version of yb
#[derive(Debug, clap::Parser)]
pub struct SelfUpdateCommand {}

#[async_trait]
impl SubcommandRunner for SelfUpdateCommand {
    async fn run(&self, _config: &mut Config, mp: &MultiProgress) -> YbResult<()> {
        let mp = mp.clone();
        tokio::task::spawn_blocking(move || {
            let status = self_update::backends::github::Update::configure()
                .repo_owner("Agilent")
                .repo_name("yb")
                .bin_name("yb")
                .show_download_progress(true)
                .current_version(cargo_crate_version!())
                .build()?
                .update()?;

            let version = status.version();
            if status.is_updated() {
                mp.note(format!("Updated to version {version}"));
            } else {
                mp.note(format!("Version {version} is up-to-date!"));
            }

            Ok(())
        })
        .await?
    }
}
