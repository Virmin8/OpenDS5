// SPDX-License-Identifier: AGPL-3.0-only
//! Plays on the controller. Channels 1 and 2 are its speaker, 3 and 4 its
//! haptics.

use super::haptics::{Processor, is_bridge};
use super::stream::{Capture, Playback};
use super::{endpoints, handle, owned, programs, sessions};
use crate::Result;
use crate::bridge::{AudioHaptics, AudioHapticsEvent};
use crate::protocol::HostPersonaMode;
use crate::settings::HapticsSource;
use crate::sound::{SAMPLE_RATE, test_haptics};
use std::collections::VecDeque;
use std::os::windows::io::OwnedHandle;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::IMMDevice;
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW, INFINITE, SetEvent,
    WaitForMultipleObjects,
};
use windows::core::w;

/// Sound may come in faster than it goes out; more delay would be felt.
const MAX_QUEUED: usize = 48 * 40;
const KEPT: usize = 48 * 20;
/// Not every device tells when it is ready.
const POLL_MS: u32 = 10;
const TEST_TIMEOUT: Duration = Duration::from_secs(10);

fn new_event() -> Result<OwnedHandle> {
    // SAFETY: a plain call. The event stays set until all have seen it.
    Ok(owned(unsafe { CreateEventW(None, true, false, None) }?))
}

fn wait(handles: &[HANDLE], timeout: u32) -> Option<usize> {
    // SAFETY: the callers keep the handles open.
    let result = unsafe { WaitForMultipleObjects(handles, false, timeout) }.0;
    let index = result.wrapping_sub(WAIT_OBJECT_0.0) as usize;
    (index < handles.len()).then_some(index)
}

/// Tells Windows that this thread is for sound, until dropped.
struct Priority(Option<HANDLE>);

impl Priority {
    fn new() -> Self {
        let mut index = 0;
        // SAFETY: plain call; the index is only written to.
        Self(unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut index) }.ok())
    }
}

impl Drop for Priority {
    fn drop(&mut self) {
        if let Some(task) = self.0 {
            // SAFETY: the task is this thread's.
            let _ = unsafe { AvRevertMmThreadCharacteristics(task) };
        }
    }
}

/// Passes sound on until one of `ends` happens, and tells which.
fn pass(
    capture: &Capture, playback: &Playback, ends: &[HANDLE],
    mut change: impl FnMut([f32; 2]) -> [f32; 4], stopped: &dyn Fn() -> bool,
) -> Result<Option<usize>> {
    let _priority = Priority::new();
    let mut queue = VecDeque::with_capacity(MAX_QUEUED * 2);
    playback.write(&mut queue)?;
    capture.start()?;
    playback.start()?;
    let handles: Vec<_> = ends.iter().copied().chain([capture.ready(), playback.ready()]).collect();
    while !stopped() {
        if let Some(end) = wait(&handles, POLL_MS).filter(|index| *index < ends.len()) {
            return Ok(Some(end));
        }
        capture.read(|frame| queue.push_back(change(frame)))?;
        if queue.len() > MAX_QUEUED {
            queue.drain(..queue.len() - KEPT);
        }
        playback.write(&mut queue)?;
    }
    Ok(None)
}

fn play(device: &IMMDevice, rate: u32, frames: Vec<[f32; 4]>, needs_haptics: bool) -> Result<()> {
    let playback = open_playback(device, rate, needs_haptics)?;
    let deadline = Instant::now() + TEST_TIMEOUT;
    let mut queue = VecDeque::from(frames);
    playback.write(&mut queue)?;
    playback.start()?;
    while playback.write(&mut queue)? {
        if Instant::now() >= deadline {
            return Err("The test timed out.".into());
        }
        wait(&[playback.ready()], POLL_MS);
    }
    // The end is still in the buffer.
    thread::sleep(Duration::from_millis(40));
    Ok(())
}

fn open_playback(device: &IMMDevice, rate: u32, needs_haptics: bool) -> Result<Playback> {
    let playback = Playback::new(device, rate)?;
    if needs_haptics && playback.channels() < 4 {
        return Err("The controller's audio device has no haptics channels.".into());
    }
    Ok(playback)
}

pub fn play_haptics_test(gain_percent: u16, persona: HostPersonaMode) -> Result<()> {
    let device = endpoints::output(&endpoints::enumerator()?, persona)?;
    play(&device, SAMPLE_RATE, test_haptics(gain_percent), true)
}

pub fn play_speaker_test(sound: &Path, volume_percent: u16, persona: HostPersonaMode) -> Result<()> {
    let volume = f32::from(volume_percent.min(100)) / 100.0;
    let (rate, frames) = decode(&std::fs::read(sound)?, volume)?;
    play(&endpoints::output(&endpoints::enumerator()?, persona)?, rate, frames, false)
}

fn decode(mp3: &[u8], volume: f32) -> Result<(u32, Vec<[f32; 4]>)> {
    let sound = nanomp3::decode_all::<f32>(mp3);
    let channels = sound.channels.ok_or("The test sound is damaged.")? as usize;
    let frames = sound.samples.chunks_exact(channels);
    let frames = frames.map(|frame| [frame[0] * volume, frame[channels - 1] * volume, 0.0, 0.0]).collect();
    Ok((sound.sample_rate, frames))
}

/// Plays the controller's microphone on the default output until `stopped`.
pub fn listen_to_mic(stopped: &dyn Fn() -> bool) -> Result<()> {
    let enumerator = endpoints::enumerator()?;
    let capture = Capture::input(&endpoints::mic(&enumerator)?, SAMPLE_RATE)?;
    let playback = open_playback(&endpoints::default_output(&enumerator)?, SAMPLE_RATE, false)?;
    pass(&capture, &playback, &[], |[left, right]| [left, right, 0.0, 0.0], stopped).map(drop)
}

/// Haptics that follow the computer's sound or a program's, until dropped.
pub struct HapticsPlayer {
    config: Arc<Mutex<Processor>>,
    source: (HapticsSource, HostPersonaMode),
    stop: Arc<OwnedHandle>,
}

impl HapticsPlayer {
    pub fn start(config: &AudioHaptics, event: impl Fn(AudioHapticsEvent) + Send + 'static) -> Result<Self> {
        let stop = Arc::new(new_event()?);
        let processor = Arc::new(Mutex::new(Processor::new(config)));
        let source = (config.source.clone(), config.persona);
        let (shared, stopped, route) = (processor.clone(), stop.clone(), source.clone());
        thread::spawn(move || {
            let result = follow(&route, &shared, &stopped, &event);
            if wait(&[handle(&*stopped)], 0).is_none() {
                event(result.unwrap_or_else(|error| AudioHapticsEvent::Stopped(error.to_string())));
            }
        });
        Ok(Self { config: processor, source, stop })
    }

    /// Whether it already follows the same source with the same device.
    pub fn suits(&self, config: &AudioHaptics) -> bool {
        self.source.0 == config.source && self.source.1 == config.persona
    }

    pub fn configure(&self, config: &AudioHaptics) {
        *self.config.lock().unwrap_or_else(PoisonError::into_inner) = Processor::new(config);
    }
}

impl Drop for HapticsPlayer {
    fn drop(&mut self) {
        // SAFETY: the event is open.
        let _ = unsafe { SetEvent(handle(&*self.stop)) };
    }
}

/// Returns why it ended.
fn follow(
    (source, persona): &(HapticsSource, HostPersonaMode), processor: &Mutex<Processor>, stop: &OwnedHandle,
    event: &dyn Fn(AudioHapticsEvent),
) -> Result<AudioHapticsEvent> {
    let enumerator = endpoints::enumerator()?;
    let output = endpoints::output(&enumerator, *persona)?;
    // Keep what `ends` refers to.
    let (_watch, changed, capture);
    if let HapticsSource::App(app) = source {
        let process_id = sessions::find_process(app).ok_or("The selected program is not running.")?;
        changed = Arc::new(programs::open(process_id).ok_or("The selected program could not be followed.")?);
        capture = Capture::process(process_id, SAMPLE_RATE)?;
    } else {
        changed = Arc::new(new_event()?);
        _watch = endpoints::Watch::new(&enumerator, changed.clone())?;
        let source = endpoints::default_output(&enumerator)?;
        if is_bridge(&endpoints::name(&source)?) {
            event(AudioHapticsEvent::Bypassed);
            wait(&[handle(stop), handle(&*changed)], INFINITE);
            return Ok(AudioHapticsEvent::RouteChanged);
        }
        capture = Capture::output(&source, SAMPLE_RATE)?;
    }
    let playback = open_playback(&output, SAMPLE_RATE, true)?;
    event(AudioHapticsEvent::Playing);
    let change = |frame| processor.lock().unwrap_or_else(PoisonError::into_inner).frame(frame);
    pass(&capture, &playback, &[handle(stop), handle(&*changed)], change, &|| false)?;
    Ok(AudioHapticsEvent::RouteChanged)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_the_test_sound() {
        let sound = include_bytes!("../../../../app/src/renderer/assets/test-speaker-tone-silence-tail.mp3");
        let (rate, frames) = decode(sound, 0.5).unwrap();
        assert_eq!(rate, 32_000);
        let seconds = frames.len() as f32 / rate as f32;
        assert!((6.5..7.5).contains(&seconds), "{seconds}");
        let loudest = frames.iter().map(|frame| frame[0].abs()).fold(0.0, f32::max);
        assert!(loudest > 0.05 && loudest <= 0.6, "{loudest}");
        assert!(decode(b"nothing", 1.0).is_err());
    }
}
