use async_trait::async_trait;
use clap::builder::NonEmptyStringValueParser;
use indicatif::MultiProgress;

use crate::Config;
use crate::commands::SubcommandRunner;
use crate::core::tool_context::require_yb_env;
use crate::errors::YbResult;

/// Change the upstream Git URL for a named stream
#[derive(Debug, clap::Parser)]
pub struct StreamSetUrlCommand {
    /// Stream name, as shown by `yb stream list`
    name: String,

    /// Git URL to use for future stream updates
    #[arg(value_parser = NonEmptyStringValueParser::new())]
    url: String,
}

#[async_trait]
impl SubcommandRunner for StreamSetUrlCommand {
    async fn run(&self, config: &mut Config, _mp: &MultiProgress) -> YbResult<()> {
        let yb_env = require_yb_env(config)?;
        let stream = yb_env
            .stream_db()
            .stream(&self.name)
            .ok_or_else(|| eyre::eyre!("stream '{}' not found", self.name))?;

        stream.set_remote_url(&self.url)?;
        println!("Updated Git remote URL for stream '{}'", self.name);
        Ok(())
    }
}
