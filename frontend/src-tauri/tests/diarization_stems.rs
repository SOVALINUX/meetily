//! Speaker attribution from per-channel stems (L=mic, R=system).
//! Regression: live attribution mislabelled system-audio speech as "You"
//! (real meeting 2026-12-07_19-23-12: sys_rms ~0.1 vs mic_rms ~0.0005 on segments labelled "You").
use app_lib::audio::speaker::label_from_stems;

const SR: u32 = 48000;

/// Interleaved stereo: `secs` seconds with constant-amplitude square-ish signals per channel.
fn stems(parts: &[(f32, f32, f32)]) -> Vec<f32> {
    let mut v = Vec::new();
    for &(secs, mic, sys) in parts {
        for i in 0..(secs * SR as f32) as usize {
            let s = if i % 2 == 0 { 1.0 } else { -1.0 };
            v.push(mic * s);
            v.push(sys * s);
        }
    }
    v
}

#[test]
fn system_speech_over_mic_noise_floor_is_them() {
    // 5s: remote speaker only (mic = bluetooth noise floor)
    let s = stems(&[(5.0, 0.0005, 0.1)]);
    assert_eq!(label_from_stems(&s, SR, 1.0, 4.0), Some("Them"));
}

#[test]
fn mic_speech_is_you() {
    let s = stems(&[(5.0, 0.1, 0.0002)]);
    assert_eq!(label_from_stems(&s, SR, 1.0, 4.0), Some("You"));
}

#[test]
fn labels_follow_the_segment_window_not_the_whole_file() {
    let s = stems(&[(3.0, 0.1, 0.0), (3.0, 0.0, 0.1)]);
    assert_eq!(label_from_stems(&s, SR, 0.2, 2.8), Some("You"));
    assert_eq!(label_from_stems(&s, SR, 3.2, 5.8), Some("Them"));
}

#[test]
fn silence_or_out_of_range_is_unlabelled() {
    let s = stems(&[(2.0, 0.0, 0.0)]);
    assert_eq!(label_from_stems(&s, SR, 0.0, 2.0), None);
    assert_eq!(label_from_stems(&s, SR, 10.0, 12.0), None);
}

/// Real recording; run with STEMS=<.../stems.mp4> cargo test --test diarization_stems -- --ignored
#[test]
#[ignore]
fn real_recording_misattributed_segments_are_them() {
    let Ok(p) = std::env::var("STEMS") else { return };
    let d = app_lib::audio::decoder::decode_audio_file(std::path::Path::new(&p)).unwrap();
    assert_eq!(d.channels, 2);
    for (a, b) in [(180.39, 182.95), (182.76, 188.38), (189.96, 192.28)] {
        assert_eq!(label_from_stems(&d.samples, d.sample_rate, a, b), Some("Them"), "{a}-{b}");
    }
}
