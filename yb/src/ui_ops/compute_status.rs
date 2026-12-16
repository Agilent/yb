use std::time::Duration;

use indicatif::{MultiProgress, ProgressBar, ProgressStyle};

use crate::core::tool_context::ToolContext;
use crate::data_model::status::ComputedStatus;
use crate::errors::YbResult;
use crate::status_calculator::{StatusCalculatorOptions, StatusScan};

pub(crate) fn ui_op_compute_status(
    context: &ToolContext,
    options: StatusCalculatorOptions,
    mp: &MultiProgress,
) -> YbResult<ComputedStatus> {
    let mut scan = StatusScan::new(context, options)?;
    let progress = mp.add(
        ProgressBar::new(scan.remaining() as u64)
            .with_message("checking source directories")
            .with_style(
                ProgressStyle::with_template("{msg} [{wide_bar}] {pos}/{len}")?
                    .progress_chars("##-"),
            ),
    );
    progress.tick();
    progress.enable_steady_tick(Duration::from_millis(100));

    while let Some(path) = scan.next_source_path() {
        let name = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy();
        progress.set_message(format!("checking {name}"));

        scan.check_next()?;
        progress.inc(1);
    }

    progress.force_draw();
    progress.finish_and_clear();
    scan.finish()
}
