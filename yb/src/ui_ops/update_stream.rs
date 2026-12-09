use indicatif::{MultiProgress, ProgressBar};
use std::collections::BTreeSet;
use std::time::Duration;

use crate::errors::YbResult;
use crate::ops::update_stream::{UpdateStreamEvent, op_update_stream};
use crate::util::indicatif::{IndicatifHelpers, MultiProgressHelpers};
use crate::yb_env::{ActiveSpecStatus, YbEnv};

pub fn ui_op_update_stream(yb_env: &mut YbEnv, mp: &MultiProgress) -> YbResult<()> {
    let streams = match yb_env.active_spec_status() {
        Some(ActiveSpecStatus::Active(active_spec)) => {
            mp.note(format!("active spec: {}", active_spec.spec.name()));

            BTreeSet::from([active_spec.from_stream.clone()])
        }
        Some(ActiveSpecStatus::StreamsBroken(broken)) => {
            mp.note("one or more streams are broken; will update them all");
            broken.keys().cloned().collect()
        }
        None => {
            mp.note("no active spec; consider using the 'yb activate' command");
            return Ok(());
        }
    };

    // TODO report result in porcelain
    let mut stream_update_spinner: Option<ProgressBar> = None;
    op_update_stream(yb_env, streams, |event| match event {
        UpdateStreamEvent::Start => {
            stream_update_spinner.replace(
                mp.add(
                    ProgressBar::new_spinner()
                        .with_message("refreshing stream")
                        .with_steady_tick(Duration::from_millis(50)),
                ),
            );
        }
        UpdateStreamEvent::ActiveSpecUpdated => {
            mp.note("active spec changed - refreshing environment state");
        }
        UpdateStreamEvent::Finish(..) => {
            if let Some(stream_update_spinner) = stream_update_spinner.as_ref() {
                stream_update_spinner.finish_and_clear();
            }
        }
    })?;

    Ok(())
}
