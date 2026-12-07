use super::recording_state::DeviceType;

/// Which audio channel a transcript segment originated from.
pub enum SpeakerChannel {
    Microphone,
    System,
}

impl SpeakerChannel {
    pub fn name(&self) -> &'static str {
        match self {
            SpeakerChannel::Microphone => "You",
            SpeakerChannel::System => "Them",
        }
    }
}

impl From<&DeviceType> for SpeakerChannel {
    fn from(device_type: &DeviceType) -> Self {
        match device_type {
            DeviceType::Microphone => SpeakerChannel::Microphone,
            DeviceType::System => SpeakerChannel::System,
        }
    }
}

/// A human-readable speaker label derived from the audio channel.
///
/// Extensible: future work can parameterise display_name from config or
/// ML-based per-person identification without changing the call sites.
pub struct SpeakerLabel {
    pub display_name: String,
}

impl SpeakerLabel {
    pub fn for_channel(channel: &SpeakerChannel) -> Self {
        SpeakerLabel {
            display_name: channel.name().to_string(),
        }
    }
}

/// Minimum RMS (full scale) for a stem to count as carrying signal.
const STEM_SILENCE_RMS: f64 = 1e-3;

/// Attribute `[start_s, end_s]` to a speaker from interleaved stereo stems (L=mic, R=system).
///
/// Compares raw per-channel energy inside the segment's own window, so unlike the live
/// EMA heuristic it cannot be skewed by timing lag or the mic's noise floor.
/// Returns `None` when the window is empty or neither channel has signal.
pub fn label_from_stems(stems: &[f32], sample_rate: u32, start_s: f64, end_s: f64) -> Option<&'static str> {
    let frames = stems.len() / 2;
    let a = ((start_s.max(0.0)) * sample_rate as f64) as usize;
    let b = ((end_s * sample_rate as f64) as usize).min(frames);
    if a >= b {
        return None;
    }
    let (mut mic, mut sys) = (0f64, 0f64);
    for f in stems[a * 2..b * 2].chunks_exact(2) {
        mic += (f[0] as f64).powi(2);
        sys += (f[1] as f64).powi(2);
    }
    let n = (b - a) as f64;
    let (mic, sys) = ((mic / n).sqrt(), (sys / n).sqrt());
    if mic.max(sys) < STEM_SILENCE_RMS {
        None
    } else if sys > mic {
        Some(SpeakerChannel::System.name())
    } else {
        Some(SpeakerChannel::Microphone.name())
    }
}
