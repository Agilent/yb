use crate::errors::YbResult;
use crate::ops::update_stream::op_update_stream;
use crate::util::indicatif::MultiProgressHelpers;
use crate::yb_env::{ActiveSpecStatus, YbEnv};
use dialoguer::Confirm;
use indicatif::MultiProgress;

pub fn ui_op_check_broken_streams(yb_env: &mut YbEnv, mp: &MultiProgress) -> YbResult<()> {
    let Some(ActiveSpecStatus::StreamsBroken(broken)) = yb_env.active_spec_status() else {
        return Ok(());
    };

    mp.warn("one or more streams are broken, so the active spec could not be loaded");
    mp.note("error information follows below:");
    mp.suspend(|| eprintln!("{:?}", broken));
    mp.println("")?;
    mp.note("would you like to try refresh the broken streams?");
    let confirmed = mp.suspend(|| {
        Confirm::new()
            .with_prompt("Refresh streams?")
            .wait_for_newline(true)
            .interact()
    })?;

    if !confirmed {
        mp.warn("OK, continuing with possibly limited functionality.");
        return Ok(());
    }

    let stream_names = broken.keys().cloned().collect();
    op_update_stream(yb_env, stream_names, |_| {})?;

    Ok(())
}
