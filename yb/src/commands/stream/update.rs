use async_trait::async_trait;
use indicatif::MultiProgress;

use crate::Config;
use crate::commands::SubcommandRunner;
use crate::core::tool_context::require_yb_env;
use crate::errors::YbResult;
use crate::ui_ops::update_stream::ui_op_update_stream;

#[derive(Debug, clap::Parser)]
pub struct StreamUpdateCommand {}

#[async_trait]
impl SubcommandRunner for StreamUpdateCommand {
    async fn run(&self, config: &mut Config, mp: &MultiProgress) -> YbResult<()> {
        let mut yb_env = require_yb_env(config)?;
        ui_op_update_stream(&mut yb_env, mp)
    }
}
