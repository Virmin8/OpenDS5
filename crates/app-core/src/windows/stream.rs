// SPDX-License-Identifier: AGPL-3.0-only
//! Streams of sound, always in 32-bit floats. Windows converts to and from
//! what the devices use.

use super::{handle, owned};
use crate::Result;
use std::collections::VecDeque;
use std::mem::{ManuallyDrop, size_of};
use std::os::windows::io::OwnedHandle;
use std::slice;
use std::sync::mpsc::{Sender, channel};
use std::time::Duration;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
    AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient,
    IAudioClient, IAudioRenderClient, IMMDevice, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
    VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0,
};
use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
use windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
};
use windows::Win32::System::Com::{BLOB, CLSCTX_ALL, CoTaskMemFree};
use windows::Win32::System::Threading::CreateEventW;
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{IUnknown, Interface, Ref, implement};

const ACTIVATION_TIMEOUT: Duration = Duration::from_secs(5);
/// In units of 100 ns.
const BUFFER: i64 = 200_000;
const STEREO: u32 = 3;

fn format(rate: u32, channels: u16, mask: u32) -> WAVEFORMATEXTENSIBLE {
    let frame = channels * 4;
    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
            nChannels: channels,
            nSamplesPerSec: rate,
            nAvgBytesPerSec: rate * u32::from(frame),
            nBlockAlign: frame,
            wBitsPerSample: 32,
            cbSize: (size_of::<WAVEFORMATEXTENSIBLE>() - size_of::<WAVEFORMATEX>()) as u16,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: 32 },
        dwChannelMask: mask,
        SubFormat: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
    }
}

/// The device's number of channels and where they are.
fn layout(client: &IAudioClient) -> Result<(u16, u32)> {
    // SAFETY: the format is valid until it is freed. Its extension is only
    // read when it says that there is one.
    unsafe {
        let format = client.GetMixFormat()?;
        let base = format.read_unaligned();
        let extended = u32::from(base.wFormatTag) == WAVE_FORMAT_EXTENSIBLE;
        let mask = if extended { format.cast::<WAVEFORMATEXTENSIBLE>().read_unaligned().dwChannelMask } else { 0 };
        CoTaskMemFree(Some(format.cast()));
        Ok((base.nChannels, mask))
    }
}

struct Stream {
    client: IAudioClient,
    channels: usize,
    ready: OwnedHandle,
}

impl Stream {
    fn new(client: IAudioClient, rate: u32, (channels, mask): (u16, u32), flags: u32) -> Result<Self> {
        let format = format(rate, channels, mask);
        let flags = flags | AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        // SAFETY: the format is whole, and the event outlives the client.
        unsafe {
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, BUFFER, 0, (&raw const format).cast(), None)?;
            let ready = owned(CreateEventW(None, false, false, None)?);
            client.SetEventHandle(handle(&ready))?;
            Ok(Self { client, channels: channels.into(), ready })
        }
    }

    fn of(device: &IMMDevice, rate: u32, flags: u32) -> Result<Self> {
        // SAFETY: a plain call of a valid object.
        let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }?;
        let layout = layout(&client)?;
        Self::new(client, rate, layout, flags)
    }

    fn start(&self) -> Result<()> {
        // SAFETY: a plain call of a valid object.
        Ok(unsafe { self.client.Start() }?)
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: a plain call of a valid object.
        let _ = unsafe { self.client.Stop() };
    }
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Activated(Sender<()>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Activated_Impl {
    fn ActivateCompleted(&self, _: Ref<'_, IActivateAudioInterfaceAsyncOperation>) -> windows::core::Result<()> {
        // Nobody waits any more after the timeout.
        let _ = self.0.send(());
        Ok(())
    }
}

/// What a process and those it started play.
fn activate_process(process_id: u32) -> Result<IAudioClient> {
    // Windows may read this until it is done, even after the timeout.
    let params = Box::leak(Box::new(AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: process_id,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            },
        },
    }));
    let blob = BLOB { cbSize: size_of_val(params) as u32, pBlobData: (&raw mut *params).cast() };
    // Dropping it would free `params` as if COM had made it.
    let variant = ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                Anonymous: PROPVARIANT_0_0_0 { blob },
                ..Default::default()
            }),
        },
    });
    let (sender, done) = channel();
    let handler: IActivateAudioInterfaceCompletionHandler = Activated(sender).into();
    // SAFETY: the parameters are valid, and the results are only read once
    // the operation is done.
    unsafe {
        let operation = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, &IAudioClient::IID, Some(&*variant), &handler,
        )?;
        done.recv_timeout(ACTIVATION_TIMEOUT).map_err(|_| "Timed out while activating process loopback audio.")?;
        drop(Box::from_raw(params));
        let (mut result, mut client) = (Default::default(), None::<IUnknown>);
        operation.GetActivateResult(&mut result, &mut client)?;
        result.ok()?;
        Ok(client.ok_or("Windows gave no stream of the program.")?.cast()?)
    }
}

pub struct Capture {
    stream: Stream,
    service: IAudioCaptureClient,
}

impl Capture {
    fn new(stream: Stream) -> Result<Self> {
        // SAFETY: a plain call of a valid object.
        let service = unsafe { stream.client.GetService() }?;
        Ok(Self { stream, service })
    }

    /// What an output plays.
    pub fn output(device: &IMMDevice, rate: u32) -> Result<Self> {
        Self::new(Stream::of(device, rate, AUDCLNT_STREAMFLAGS_LOOPBACK)?)
    }

    pub fn input(device: &IMMDevice, rate: u32) -> Result<Self> {
        Self::new(Stream::of(device, rate, 0)?)
    }

    pub fn process(process_id: u32, rate: u32) -> Result<Self> {
        let client = activate_process(process_id)?;
        Self::new(Stream::new(client, rate, (2, STEREO), AUDCLNT_STREAMFLAGS_LOOPBACK)?)
    }

    pub fn start(&self) -> Result<()> {
        self.stream.start()
    }

    pub fn ready(&self) -> HANDLE {
        handle(&self.stream.ready)
    }

    /// The first two channels of everything that came in since.
    pub fn read(&self, mut frame: impl FnMut([f32; 2])) -> Result<()> {
        // SAFETY: Windows gives `frames` whole frames of the format asked
        // for, which stay until they are released.
        unsafe {
            while self.service.GetNextPacketSize()? > 0 {
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
                self.service.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    (0..frames).for_each(|_| frame([0.0; 2]));
                } else {
                    let samples = slice::from_raw_parts(data.cast::<f32>(), frames as usize * self.stream.channels);
                    let stereo = samples.chunks_exact(self.stream.channels);
                    stereo.for_each(|all| frame([all[0], all[all.len().min(2) - 1]]));
                }
                self.service.ReleaseBuffer(frames)?;
            }
        }
        Ok(())
    }
}

pub struct Playback {
    stream: Stream,
    service: IAudioRenderClient,
    size: usize,
    /// As much as Windows takes at once.
    period: usize,
}

impl Playback {
    pub fn new(device: &IMMDevice, rate: u32) -> Result<Self> {
        let stream = Stream::of(device, rate, 0)?;
        let mut period = 0;
        // SAFETY: plain calls of a valid object.
        unsafe {
            stream.client.GetDevicePeriod(Some(&mut period), None)?;
            let size = stream.client.GetBufferSize()? as usize;
            let period = (period as u64 * u64::from(rate)).div_ceil(10_000_000) as usize;
            let service = stream.client.GetService()?;
            Ok(Self { stream, service, size, period: period.min(size) })
        }
    }

    pub fn channels(&self) -> usize {
        self.stream.channels
    }

    pub fn start(&self) -> Result<()> {
        self.stream.start()
    }

    pub fn ready(&self) -> HANDLE {
        handle(&self.stream.ready)
    }

    /// Hands over what fits, or silence where the sound would stop. Returns
    /// whether something of the queue is still to be heard.
    pub fn write(&self, queue: &mut VecDeque<[f32; 4]>) -> Result<bool> {
        // SAFETY: the buffer has room for the frames asked for.
        unsafe {
            let waiting = self.stream.client.GetCurrentPadding()? as usize;
            let sound = queue.len().min(self.size.saturating_sub(waiting));
            let frames = sound.max(self.period.saturating_sub(waiting));
            if frames > 0 {
                let data = self.service.GetBuffer(frames as u32)?.cast::<f32>();
                let samples = slice::from_raw_parts_mut(data, frames * self.stream.channels);
                samples.fill(0.0);
                for (samples, frame) in samples.chunks_exact_mut(self.stream.channels).zip(queue.drain(..sound)) {
                    samples.iter_mut().zip(frame).for_each(|(sample, value)| *sample = value);
                }
                self.service.ReleaseBuffer(frames as u32, 0)?;
            }
            Ok(sound > 0 || !queue.is_empty())
        }
    }
}
