//! Daily recording merger.
//!
//! Completed sessions are grouped by model and by the date embedded in the
//! recorder filename (`<model>_YYYYMMDD_HHMMSS`). A daily MP4 is written to
//! `<output>/<model>/daily/YYYYMMDD.mp4`; original session videos are retained.

use crate::{
    config::settings::AppState,
    recording::{
        meta::{self, META_VERSION, VideoMeta},
        recorder::get_video_duration,
    },
};
use chrono::{Local, NaiveDate, TimeZone};
use std::{
    fmt::Write as FmtWrite,
    fs,
    io::Write as IoWrite,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, UNIX_EPOCH},
};

const LOOKBACK_DAYS: i64 = 3;
const CHECK_INTERVAL: Duration = Duration::from_secs(30 * 60);

/// Starts the desktop background task that maintains daily videos.
///
/// The task runs at launch and then every 30 minutes. Rechecking the previous
/// three days includes recordings that started before midnight but finished later.
pub async fn schedule_daily_merges(state: Arc<AppState>) {
    let mut interval = tokio::time::interval(CHECK_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        interval.tick().await;

        let settings = state.get_settings();
        let output_dir = PathBuf::from(settings.output_dir);
        let merge_format = settings.merge_format;

        match tokio::task::spawn_blocking(move || merge_recent_days(&output_dir, &merge_format))
            .await
        {
            Ok(Ok(0)) => {}
            Ok(Ok(count)) => tracing::info!(count, "Daily recording merge completed"),
            Ok(Err(error)) => tracing::warn!(%error, "Daily recording merge failed"),
            Err(error) => tracing::warn!(%error, "Daily recording merge task stopped"),
        }
    }
}

fn merge_recent_days(output_dir: &Path, merge_format: &str) -> Result<usize, String> {
    if !output_dir.is_dir() {
        return Ok(0);
    }

    let today = Local::now().date_naive();
    let mut merged_count = 0;

    for days_ago in 1..=LOOKBACK_DAYS {
        let Some(day) = today.checked_sub_signed(chrono::Duration::days(days_ago)) else {
            continue;
        };

        let entries = fs::read_dir(output_dir).map_err(|error| {
            format!("read recording directory {}: {error}", output_dir.display())
        })?;
        for entry in entries {
            let entry =
                entry.map_err(|error| format!("read recording directory entry: {error}"))?;
            let model_dir = entry.path();
            if !model_dir.is_dir() {
                continue;
            }

            let model = model_dir
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("");
            if model.is_empty() || model.starts_with('.') {
                continue;
            }

            if merge_model_day(&model_dir, model, day, merge_format)? {
                merged_count += 1;
            }
        }
    }

    Ok(merged_count)
}

fn merge_model_day(
    model_dir: &Path,
    model: &str,
    day: NaiveDate,
    merge_format: &str,
) -> Result<bool, String> {
    let inputs = collect_completed_sessions(model_dir, day, merge_format)?;
    if inputs.is_empty() {
        return Ok(false);
    }

    let daily_dir = model_dir.join("daily");
    fs::create_dir_all(&daily_dir)
        .map_err(|error| format!("create {}: {error}", daily_dir.display()))?;

    let day_key = day.format("%Y%m%d").to_string();
    let output = daily_dir.join(format!("{day_key}.mp4"));
    let concat_list = daily_dir.join(format!(".{day_key}.concat.txt"));
    let manifest = daily_dir.join(format!(".{day_key}.inputs"));
    let manifest_next = daily_dir.join(format!(".{day_key}.inputs.next"));
    let output_tmp = daily_dir.join(format!(".{day_key}.tmp.mp4"));
    let input_manifest = make_manifest(&inputs)?;

    if output.is_file()
        && fs::read_to_string(&manifest)
            .map(|existing| existing == input_manifest)
            .unwrap_or(false)
    {
        return Ok(false);
    }

    write_concat_list(&concat_list, &inputs)?;
    let result = merge_with_ffmpeg(&concat_list, &output_tmp);
    let _ = fs::remove_file(&concat_list);

    if let Err(error) = result {
        let _ = fs::remove_file(&output_tmp);
        return Err(format!("{model}/{day_key}: {error}"));
    }

    replace_file(&output_tmp, &output)?;
    fs::write(&manifest_next, input_manifest)
        .map_err(|error| format!("write {}: {error}", manifest_next.display()))?;
    replace_file(&manifest_next, &manifest)?;
    write_daily_meta(&output, day);

    tracing::info!(model, day = %day_key, output = %output.display(), "Created daily recording video");
    Ok(true)
}

fn collect_completed_sessions(
    model_dir: &Path,
    day: NaiveDate,
    merge_format: &str,
) -> Result<Vec<PathBuf>, String> {
    let mut inputs = Vec::new();
    let entries = fs::read_dir(model_dir)
        .map_err(|error| format!("read {}: {error}", model_dir.display()))?;

    for entry in entries {
        let entry = entry.map_err(|error| format!("read recording entry: {error}"))?;
        let path = entry.path();
        if !path.is_file()
            || path.extension().and_then(|extension| extension.to_str()) != Some(merge_format)
            || recording_day(&path) != Some(day)
        {
            continue;
        }

        if let Some(meta) = meta::read_meta(&path)
            && !is_completed_status(&meta.status)
        {
            continue;
        }

        inputs.push(path);
    }

    inputs.sort();
    Ok(inputs)
}

fn is_completed_status(status: &str) -> bool {
    !matches!(
        status,
        "recording" | "merging_waiting" | "merging" | "pp_waiting" | "pp_running"
    )
}

fn recording_day(path: &Path) -> Option<NaiveDate> {
    let stem = path.file_stem()?.to_str()?;
    let mut parts = stem.rsplitn(3, '_');
    let time = parts.next()?;
    let date = parts.next()?;
    let model = parts.next()?;

    if model.is_empty()
        || date.len() != 8
        || time.len() != 6
        || !date.bytes().all(|byte| byte.is_ascii_digit())
        || !time.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }

    NaiveDate::parse_from_str(date, "%Y%m%d").ok()
}

fn make_manifest(inputs: &[PathBuf]) -> Result<String, String> {
    let mut manifest = String::new();

    for input in inputs {
        let metadata = fs::metadata(input)
            .map_err(|error| format!("read metadata for {}: {error}", input.display()))?;
        let modified = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        let path = input.to_string_lossy().replace('\\', "/");
        writeln!(&mut manifest, "{path}|{}|{modified}", metadata.len())
            .map_err(|error| format!("build input manifest: {error}"))?;
    }

    Ok(manifest)
}

fn write_concat_list(path: &Path, inputs: &[PathBuf]) -> Result<(), String> {
    let mut file =
        fs::File::create(path).map_err(|error| format!("create {}: {error}", path.display()))?;

    for input in inputs {
        let input = input.to_string_lossy().replace('\\', "/");
        let escaped = input.replace('\'', r"'\''");
        writeln!(file, "file '{escaped}'")
            .map_err(|error| format!("write {}: {error}", path.display()))?;
    }

    Ok(())
}

fn merge_with_ffmpeg(concat_list: &Path, output_tmp: &Path) -> Result<(), String> {
    let stream_copy = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "warning",
            "-y",
            "-f",
            "concat",
            "-safe",
            "0",
            "-i",
        ])
        .arg(concat_list)
        .args([
            "-map",
            "0:v:0?",
            "-map",
            "0:a?",
            "-c",
            "copy",
            "-movflags",
            "+faststart",
        ])
        .arg(output_tmp)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    if matches!(stream_copy, Ok(status) if status.success()) {
        return Ok(());
    }

    let _ = fs::remove_file(output_tmp);
    tracing::warn!(output = %output_tmp.display(), "Daily stream-copy merge failed; re-encoding video");

    let reencode = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "warning",
            "-y",
            "-f",
            "concat",
            "-safe",
            "0",
            "-i",
        ])
        .arg(concat_list)
        .args([
            "-map",
            "0:v:0?",
            "-map",
            "0:a?",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "20",
            "-c:a",
            "aac",
            "-b:a",
            "192k",
            "-movflags",
            "+faststart",
        ])
        .arg(output_tmp)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|error| format!("start ffmpeg: {error}"))?;

    if reencode.success() {
        Ok(())
    } else {
        Err(format!("ffmpeg exited with {reencode}"))
    }
}

fn replace_file(source: &Path, destination: &Path) -> Result<(), String> {
    if destination.exists() {
        fs::remove_file(destination)
            .map_err(|error| format!("remove {}: {error}", destination.display()))?;
    }
    fs::rename(source, destination).map_err(|error| {
        format!(
            "rename {} to {}: {error}",
            source.display(),
            destination.display()
        )
    })
}

fn write_daily_meta(output: &Path, day: NaiveDate) {
    let started_at = day
        .and_hms_opt(0, 0, 0)
        .and_then(|time| Local.from_local_datetime(&time).single())
        .map(|time| time.to_rfc3339())
        .unwrap_or_else(|| format!("{day}T00:00:00"));

    let meta = VideoMeta {
        meta_version: META_VERSION,
        status: "finish".to_string(),
        started_at,
        size_bytes: fs::metadata(output)
            .map(|metadata| metadata.len())
            .unwrap_or(0),
        video_duration_secs: get_video_duration(output),
        pp_results: None,
        module_outputs: None,
    };
    meta::write_meta(output, &meta);
}

#[cfg(test)]
mod tests {
    use super::recording_day;
    use std::path::Path;

    #[test]
    fn extracts_day_from_recording_name() {
        assert_eq!(
            recording_day(Path::new("alice_demo_20260726_235959.mp4")).map(|day| day.to_string()),
            Some("2026-07-26".to_string())
        );
    }

    #[test]
    fn ignores_daily_output_name() {
        assert_eq!(recording_day(Path::new("20260726.mp4")), None);
    }
}
