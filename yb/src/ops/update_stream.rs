use std::collections::BTreeSet;

use crate::errors::YbResult;
use crate::yb_env::{ActiveSpecStatus, YbEnv};

pub struct UpdateStreamResult {
    pub active_spec_updated: bool,
}

pub enum UpdateStreamEvent<'a> {
    Start,
    ActiveSpecUpdated,
    Finish(&'a UpdateStreamResult),
}

pub fn op_update_stream<F>(
    yb_env: &mut YbEnv,
    stream_names: BTreeSet<String>,
    mut c: F,
) -> YbResult<UpdateStreamResult>
where
    F: FnMut(UpdateStreamEvent),
{
    c(UpdateStreamEvent::Start);

    for name in &stream_names {
        let stream = yb_env
            .stream_db_mut()
            .stream_mut(name)
            .ok_or_else(|| eyre::eyre!("stream '{}' not found", name))?;
        stream.pull()?;
    }

    yb_env.refresh_active_spec_status()?;

    let mut was_updated = false;
    if let Some(ActiveSpecStatus::Active(active_spec)) = yb_env.active_spec_status() {
        if stream_names.contains(&active_spec.from_stream) {
            let stream = yb_env.stream_db().stream(&active_spec.from_stream).unwrap();
            let reloaded_spec = stream.get_spec_by_name(active_spec.name()).unwrap();
            if *reloaded_spec != active_spec.spec {
                let mut updated = active_spec.clone();
                updated.spec = reloaded_spec.clone();
                c(UpdateStreamEvent::ActiveSpecUpdated);
                yb_env.activate_spec(updated)?;
                was_updated = true;
            }
        }
    }

    let ret = UpdateStreamResult {
        active_spec_updated: was_updated,
    };

    c(UpdateStreamEvent::Finish(&ret));

    Ok(ret)
}
