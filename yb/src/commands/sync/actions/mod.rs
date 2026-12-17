use std::fmt::Debug;

pub(crate) use basic::*;
pub(crate) use bblayers::*;
pub(crate) use migrate::MigrateRepoSyncAction;

use crate::errors::YbResult;

pub mod basic;
pub mod bblayers;
mod migrate;

pub trait SyncAction: Debug + Send + Sync {
    fn is_force_required(&self) -> bool;
    fn apply(&self) -> YbResult<()>;
}
