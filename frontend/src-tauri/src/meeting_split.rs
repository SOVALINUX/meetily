//! Split a saved meeting into two at a transcript segment.
//!
//! The original keeps its id/title and everything before the segment; a new meeting gets the
//! segment and everything after it, with audio offsets rebased to 0. Summaries are discarded in
//! both. Files are cut first, then the DB transaction commits; the DB is the source of truth, so
//! folder mirrors (`metadata.json`, `transcripts.json`) are best-effort after the commit.

use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;
use sqlx::SqlitePool;
use std::path::{Path, PathBuf};
use uuid::Uuid;

use crate::audio::audio_processing::sanitize_filename;
use crate::audio::ffmpeg::trim_audio;
use crate::audio::retranscription::find_audio_file;
use crate::database::models::Transcript;
use crate::database::repositories::meeting::MeetingsRepository;
use crate::summary::metadata::write_metadata_fields;

const STEMS_FILE: &str = "stems.mp4";

/// Temp file in the original folder holding the head of a cut file until the DB commits.
type HeadSwap = (PathBuf, PathBuf);

pub async fn split_meeting(pool: &SqlitePool, meeting_id: &str, segment_id: &str) -> Result<String> {
    let meeting = MeetingsRepository::get_meeting_metadata(pool, meeting_id)
        .await?
        .ok_or_else(|| anyhow!("Meeting not found"))?;

    let rows: Vec<Transcript> = sqlx::query_as(
        "SELECT * FROM transcripts WHERE meeting_id = ? ORDER BY audio_start_time ASC, rowid ASC",
    )
    .bind(meeting_id)
    .fetch_all(pool)
    .await?;

    if rows.iter().any(|t| t.audio_start_time.is_none()) {
        bail!("This meeting has no audio timing data and cannot be split");
    }
    let idx = rows
        .iter()
        .position(|t| t.id == segment_id)
        .ok_or_else(|| anyhow!("Transcript segment not found"))?;
    if idx == 0 {
        bail!("Cannot split before the first segment");
    }
    let split_at = rows[idx].audio_start_time.unwrap_or_default();

    let new_id = format!("meeting-{}", Uuid::new_v4());
    let new_title = format!("{} (part 2)", meeting.display_title());

    // Files first: cut into the new folder and temp head files. Nothing in the original changes yet.
    let old_folder = meeting
        .folder_path
        .as_deref()
        .map(Path::new)
        .filter(|p| p.is_dir())
        .map(Path::to_path_buf);
    // Recording start (metadata.json) is the base; the DB created_at is the save time, after the recording ended.
    let base_start = old_folder
        .as_deref()
        .and_then(|f| std::fs::read_to_string(f.join("metadata.json")).ok())
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| v["created_at"].as_str().and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()))
        .map(|d| d.with_timezone(&chrono::Utc))
        .unwrap_or(meeting.created_at.0);
    let new_created = base_start + chrono::Duration::milliseconds((split_at * 1000.0) as i64);
    let mut new_folder = None;
    let mut swaps = Vec::new();
    if let Some(old) = &old_folder {
        let folder = sibling_folder(old, &new_title);
        let (old, f) = (old.clone(), folder.clone());
        swaps = tokio::task::spawn_blocking(move || cut_audio_files(&old, &f, split_at))
            .await
            .context("Audio cut task panicked")??;
        new_folder = Some(folder);
    }

    let db_result = commit_split(pool, meeting_id, &new_id, &new_title, new_created, new_folder.as_deref(), &rows[idx..], split_at).await;
    if let Err(e) = db_result {
        if let Some(f) = &new_folder {
            let _ = std::fs::remove_dir_all(f);
        }
        for (tmp, _) in &swaps {
            let _ = std::fs::remove_file(tmp);
        }
        return Err(e.into());
    }

    // Committed: truncate the original's files and refresh both folders' mirrors.
    for (tmp, dest) in &swaps {
        if let Err(e) = std::fs::rename(tmp, dest) {
            log::error!("Failed to truncate {}: {}", dest.display(), e);
        }
    }
    if let (Some(old), Some(new)) = (&old_folder, &new_folder) {
        if let Err(e) = mirror_folders(old, new, &new_id, &new_title, new_created, split_at) {
            log::error!("Failed to mirror split into meeting folders: {:#}", e);
        }
    }

    Ok(new_id)
}

#[allow(clippy::too_many_arguments)]
async fn commit_split(
    pool: &SqlitePool,
    meeting_id: &str,
    new_id: &str,
    new_title: &str,
    new_created: chrono::DateTime<chrono::Utc>,
    new_folder: Option<&Path>,
    moved: &[Transcript],
    split_at: f64,
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    let now = chrono::Utc::now();

    sqlx::query(
        "INSERT INTO meetings (id, title, user_title, created_at, updated_at, folder_path) VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(new_id)
    .bind(new_title)
    .bind(new_title)
    .bind(new_created)
    .bind(now)
    .bind(new_folder.map(|f| f.to_string_lossy().to_string()))
    .execute(&mut *tx)
    .await?;

    for t in moved {
        sqlx::query(
            "UPDATE transcripts SET meeting_id = ?, audio_start_time = ?, audio_end_time = ? WHERE id = ?",
        )
        .bind(new_id)
        .bind(t.audio_start_time.map(|s| (s - split_at).max(0.0)))
        .bind(t.audio_end_time.map(|e| (e - split_at).max(0.0)))
        .bind(&t.id)
        .execute(&mut *tx)
        .await?;
    }

    sqlx::query(
        "INSERT INTO meeting_notes (meeting_id, notes_markdown, notes_json, created_at, updated_at)
         SELECT ?, notes_markdown, notes_json, created_at, updated_at FROM meeting_notes WHERE meeting_id = ?",
    )
    .bind(new_id)
    .bind(meeting_id)
    .execute(&mut *tx)
    .await?;

    for id in [meeting_id, new_id] {
        sqlx::query("DELETE FROM summary_processes WHERE meeting_id = ?").bind(id).execute(&mut *tx).await?;
        sqlx::query("DELETE FROM transcript_chunks WHERE meeting_id = ?").bind(id).execute(&mut *tx).await?;
    }
    sqlx::query("UPDATE meetings SET updated_at = ? WHERE id = ?")
        .bind(now)
        .bind(meeting_id)
        .execute(&mut *tx)
        .await?;

    tx.commit().await
}

/// Unique new folder next to the original (folder names are minute-granular, so add a suffix).
fn sibling_folder(old: &Path, title: &str) -> PathBuf {
    let name = format!(
        "{}_{}_{}",
        sanitize_filename(title),
        chrono::Utc::now().format("%Y-%m-%d_%H-%M"),
        &Uuid::new_v4().simple().to_string()[..6]
    );
    old.parent().unwrap_or(old).join(name)
}

/// Cut mixed audio and stems at the same offset: tail → new folder, head → temp file beside the
/// original (returned for a post-commit swap). Cleans up after itself on failure.
fn cut_audio_files(old: &Path, new: &Path, split_at: f64) -> Result<Vec<HeadSwap>> {
    std::fs::create_dir_all(new)?;
    let mut swaps = Vec::new();
    let result = (|| -> Result<()> {
        let mut files = Vec::new();
        if let Ok(audio) = find_audio_file(old) {
            files.push(audio);
        }
        let stems = old.join(STEMS_FILE);
        if stems.is_file() && !files.contains(&stems) {
            files.push(stems);
        }
        for src in files {
            let name = src.file_name().ok_or_else(|| anyhow!("Bad audio file name"))?.to_string_lossy().to_string();
            trim_audio(&src, &new.join(&name), Some(split_at), None)?;
            let tmp = old.join(format!(".split-{name}"));
            swaps.push((tmp.clone(), src.clone()));
            trim_audio(&src, &tmp, None, Some(split_at))?;
        }
        Ok(())
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_dir_all(new);
        for (tmp, _) in &swaps {
            let _ = std::fs::remove_file(tmp);
        }
        return Err(e);
    }
    Ok(swaps)
}

fn mirror_folders(
    old: &Path,
    new: &Path,
    new_id: &str,
    new_title: &str,
    new_created: chrono::DateTime<chrono::Utc>,
    split_at: f64,
) -> Result<()> {
    let old_meta = old.join("metadata.json");
    let old_duration = std::fs::read_to_string(&old_meta)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| v["duration_seconds"].as_f64());
    if old_meta.exists() {
        std::fs::copy(&old_meta, new.join("metadata.json"))?;
    }

    let mut new_fields = vec![
        ("meeting_id", Some(Value::from(new_id))),
        ("meeting_name", Some(Value::from(new_title))),
        ("user_title", Some(Value::from(new_title))),
        ("created_at", Some(Value::from(new_created.to_rfc3339()))),
        ("summary", None),
    ];
    let mut old_fields = vec![("summary", None)];
    if let Some(total) = old_duration {
        new_fields.push(("duration_seconds", Some(Value::from((total - split_at).max(0.0)))));
        old_fields.push(("duration_seconds", Some(Value::from(split_at))));
    }
    write_metadata_fields(new, new_fields)?;
    write_metadata_fields(old, old_fields)?;

    split_transcripts_json(old, new, split_at)
}

/// Partition `transcripts.json` segments by audio offset; moved ones are rebased to 0.
fn split_transcripts_json(old: &Path, new: &Path, split_at: f64) -> Result<()> {
    let path = old.join("transcripts.json");
    if !path.exists() {
        return Ok(());
    }
    let mut doc: Value = serde_json::from_str(&std::fs::read_to_string(&path)?)?;
    let segments = doc["segments"].as_array().cloned().unwrap_or_default();
    let (head, mut tail): (Vec<Value>, Vec<Value>) = segments
        .into_iter()
        .partition(|s| s["audio_start_time"].as_f64().unwrap_or(0.0) < split_at);

    for seg in &mut tail {
        for key in ["audio_start_time", "audio_end_time"] {
            if let Some(v) = seg[key].as_f64() {
                seg[key] = Value::from((v - split_at).max(0.0));
            }
        }
        if let Some(start) = seg["audio_start_time"].as_f64() {
            let secs = start as u64;
            seg["display_time"] = Value::from(format!("[{:02}:{:02}]", secs / 60, secs % 60));
        }
    }

    let now = chrono::Utc::now().to_rfc3339();
    for (folder, segs) in [(new, tail), (old, head)] {
        doc["total_segments"] = Value::from(segs.len());
        doc["segments"] = Value::Array(segs);
        doc["last_updated"] = Value::from(now.clone());
        let tmp = folder.join(".transcripts.json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(&doc)?)?;
        std::fs::rename(&tmp, folder.join("transcripts.json"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    async fn seeded_pool() -> SqlitePool {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        pool
    }

    async fn seed(pool: &SqlitePool, folder: Option<&Path>) {
        sqlx::query("INSERT INTO meetings (id, title, created_at, updated_at, folder_path) VALUES ('m1', 'Standup', '2026-01-01T10:00:00Z', '2026-01-01T10:00:00Z', ?)")
            .bind(folder.map(|f| f.to_string_lossy().to_string()))
            .execute(pool)
            .await
            .unwrap();
        for (i, (start, end)) in [(0.0, 10.0), (10.0, 20.0), (60.0, 70.0), (70.0, 80.0)].iter().enumerate() {
            sqlx::query("INSERT INTO transcripts (id, meeting_id, transcript, timestamp, audio_start_time, audio_end_time, duration) VALUES (?, 'm1', ?, 't', ?, ?, 10.0)")
                .bind(format!("t{i}"))
                .bind(format!("text {i}"))
                .bind(start)
                .bind(end)
                .execute(pool)
                .await
                .unwrap();
        }
        sqlx::query("INSERT INTO meeting_notes (meeting_id, notes_markdown, created_at, updated_at) VALUES ('m1', 'my notes', 'x', 'x')")
            .execute(pool).await.unwrap();
        sqlx::query("INSERT INTO summary_processes (meeting_id, status, created_at, updated_at) VALUES ('m1', 'completed', 'x', 'x')")
            .execute(pool).await.unwrap();
    }

    async fn starts(pool: &SqlitePool, id: &str) -> Vec<f64> {
        sqlx::query_as::<_, (f64,)>("SELECT audio_start_time FROM transcripts WHERE meeting_id = ? ORDER BY audio_start_time")
            .bind(id).fetch_all(pool).await.unwrap().into_iter().map(|r| r.0).collect()
    }

    #[tokio::test]
    async fn splits_transcripts_notes_summary_and_files_without_audio() {
        let pool = seeded_pool().await;
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old");
        std::fs::create_dir(&old).unwrap();
        std::fs::write(old.join("metadata.json"), json!({"meeting_id":"m1","created_at":"2026-01-01T09:00:00+00:00","duration_seconds":80.0,"summary":{"x":1}}).to_string()).unwrap();
        std::fs::write(old.join("transcripts.json"), json!({"segments":[
            {"audio_start_time":0.0,"audio_end_time":10.0},{"audio_start_time":10.0,"audio_end_time":20.0},
            {"audio_start_time":60.0,"audio_end_time":70.0},{"audio_start_time":70.0,"audio_end_time":80.0}]}).to_string()).unwrap();
        seed(&pool, Some(&old)).await;

        let new_id = split_meeting(&pool, "m1", "t2").await.unwrap();

        assert_eq!(starts(&pool, "m1").await, vec![0.0, 10.0]);
        assert_eq!(starts(&pool, &new_id).await, vec![0.0, 10.0]);
        let (title, user_title, folder): (String, Option<String>, Option<String>) =
            sqlx::query_as("SELECT title, user_title, folder_path FROM meetings WHERE id = ?").bind(&new_id).fetch_one(&pool).await.unwrap();
        assert_eq!((title.as_str(), user_title.as_deref()), ("Standup (part 2)", Some("Standup (part 2)")));
        let notes = MeetingsRepository::get_meeting_notes(&pool, &new_id).await.unwrap();
        assert_eq!(notes, "my notes");
        assert_eq!(MeetingsRepository::get_meeting_notes(&pool, "m1").await.unwrap(), "my notes");
        let summaries: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM summary_processes").fetch_one(&pool).await.unwrap();
        assert_eq!(summaries.0, 0);

        let new_folder = PathBuf::from(folder.unwrap());
        let new_meta: Value = serde_json::from_str(&std::fs::read_to_string(new_folder.join("metadata.json")).unwrap()).unwrap();
        assert_eq!(new_meta["meeting_id"], new_id.as_str());
        assert_eq!(new_meta["duration_seconds"], 20.0);
        // recording start (09:00) + 60s split offset, not DB created_at (10:00)
        assert_eq!(new_meta["created_at"], "2026-01-01T09:01:00+00:00");
        let (db_created,): (String,) = sqlx::query_as("SELECT created_at FROM meetings WHERE id = ?").bind(&new_id).fetch_one(&pool).await.unwrap();
        assert!(db_created.starts_with("2026-01-01T09:01:00"), "{db_created}");
        assert!(new_meta.get("summary").is_none());
        let old_meta: Value = serde_json::from_str(&std::fs::read_to_string(old.join("metadata.json")).unwrap()).unwrap();
        assert_eq!(old_meta["duration_seconds"], 60.0);
        let new_tr: Value = serde_json::from_str(&std::fs::read_to_string(new_folder.join("transcripts.json")).unwrap()).unwrap();
        assert_eq!(new_tr["segments"][0]["audio_start_time"], 0.0);
        assert_eq!(new_tr["total_segments"], 2);
        let old_tr: Value = serde_json::from_str(&std::fs::read_to_string(old.join("transcripts.json")).unwrap()).unwrap();
        assert_eq!(old_tr["total_segments"], 2);
    }

    #[tokio::test]
    async fn rejects_first_segment_and_leaves_meeting_untouched() {
        let pool = seeded_pool().await;
        seed(&pool, None).await;
        assert!(split_meeting(&pool, "m1", "t0").await.is_err());
        assert!(split_meeting(&pool, "m1", "missing").await.is_err());
        assert_eq!(starts(&pool, "m1").await.len(), 4);
        let meetings: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM meetings").fetch_one(&pool).await.unwrap();
        assert_eq!(meetings.0, 1);
    }

    #[tokio::test]
    async fn db_failure_removes_new_folder() {
        let pool = seeded_pool().await;
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old");
        std::fs::create_dir(&old).unwrap();
        seed(&pool, Some(&old)).await;
        sqlx::query("DROP TABLE meeting_notes").execute(&pool).await.unwrap(); // force commit_split to fail

        assert!(split_meeting(&pool, "m1", "t2").await.is_err());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        assert_eq!(starts(&pool, "m1").await.len(), 4);
    }

    #[tokio::test]
    async fn cuts_audio_when_ffmpeg_available() {
        if crate::audio::ffmpeg::find_ffmpeg_path().is_none() {
            return;
        }
        let pool = seeded_pool().await;
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old");
        std::fs::create_dir(&old).unwrap();
        let ff = crate::audio::ffmpeg::find_ffmpeg_path().unwrap();
        let ok = std::process::Command::new(ff)
            .args(["-y", "-loglevel", "error", "-f", "lavfi", "-i", "sine=duration=80", "-ac", "2"])
            .arg(old.join("audio.mp4"))
            .status();
        if !matches!(ok, Ok(s) if s.success()) {
            return; // ffmpeg unusable in this environment
        }
        std::fs::copy(old.join("audio.mp4"), old.join("stems.mp4")).unwrap();
        seed(&pool, Some(&old)).await;

        let new_id = split_meeting(&pool, "m1", "t2").await.unwrap();
        let (folder,): (String,) = sqlx::query_as("SELECT folder_path FROM meetings WHERE id = ?").bind(&new_id).fetch_one(&pool).await.unwrap();
        let new = PathBuf::from(folder);
        let dur = |p: PathBuf| crate::audio::decoder::decode_audio_file(&p).unwrap().duration_seconds;
        assert!((dur(old.join("audio.mp4")) - 60.0).abs() < 0.5);
        assert!((dur(new.join("audio.mp4")) - 20.0).abs() < 0.5);
        assert!((dur(old.join("stems.mp4")) - 60.0).abs() < 0.5);
        assert!((dur(new.join("stems.mp4")) - 20.0).abs() < 0.5);
        assert!(!old.join(".split-audio.mp4").exists());
    }
}
