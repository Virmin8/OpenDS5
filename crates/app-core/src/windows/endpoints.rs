// SPDX-License-Identifier: AGPL-3.0-only
//! The sound devices.

use super::haptics::{find_mic, find_output, is_bridge};
use super::{handle, use_com};
use crate::Result;
use crate::protocol::HostPersonaMode;
use std::os::windows::io::OwnedHandle;
use std::sync::Arc;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::{
    DEVICE_STATE, DEVICE_STATE_ACTIVE, EDataFlow, ERole, IMMDevice, IMMDeviceEnumerator, IMMNotificationClient,
    IMMNotificationClient_Impl, MMDeviceEnumerator, eCapture, eConsole, eMultimedia, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, STGM_READ};
use windows::Win32::System::Threading::SetEvent;
use windows::core::{GUID, HRESULT, IUnknown, IUnknown_Vtbl, PCWSTR, implement, interface};

const POLICY: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

/// What Windows' own sound settings use. Only the last function is called;
/// the others keep its place.
#[interface("f8679f50-850a-41cf-9c72-430f290290c8")]
unsafe trait IPolicyConfig: IUnknown {
    fn get_mix_format(&self) -> HRESULT;
    fn get_device_format(&self) -> HRESULT;
    fn reset_device_format(&self) -> HRESULT;
    fn set_device_format(&self) -> HRESULT;
    fn get_processing_period(&self) -> HRESULT;
    fn set_processing_period(&self) -> HRESULT;
    fn get_share_mode(&self) -> HRESULT;
    fn set_share_mode(&self) -> HRESULT;
    fn get_property_value(&self) -> HRESULT;
    fn set_property_value(&self) -> HRESULT;
    fn set_default_endpoint(&self, id: PCWSTR, role: ERole) -> HRESULT;
}

pub(super) fn enumerator() -> Result<IMMDeviceEnumerator> {
    use_com();
    // SAFETY: COM is in use.
    Ok(unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }?)
}

pub(super) fn name(device: &IMMDevice) -> Result<String> {
    // SAFETY: plain calls of a valid object.
    Ok(unsafe { device.OpenPropertyStore(STGM_READ)?.GetValue(&PKEY_Device_FriendlyName) }?.to_string())
}

pub(super) fn devices(enumerator: &IMMDeviceEnumerator, flow: EDataFlow) -> Result<Vec<(IMMDevice, String)>> {
    // SAFETY: plain calls of valid objects.
    unsafe {
        let list = enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
        let devices = (0..list.GetCount()?).map(|index| list.Item(index));
        // Devices can vanish meanwhile.
        Ok(devices.flatten().filter_map(|device| Some((device.clone(), name(&device).ok()?))).collect())
    }
}

pub(super) fn default_output(enumerator: &IMMDeviceEnumerator) -> Result<IMMDevice> {
    // SAFETY: a plain call of a valid object.
    Ok(unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia) }?)
}

pub(super) fn output(enumerator: &IMMDeviceEnumerator, persona: HostPersonaMode) -> Result<IMMDevice> {
    let devices = devices(enumerator, eRender)?;
    find_output(&devices, persona).cloned().ok_or_else(|| {
        let names: Vec<_> = devices.iter().map(|(_, name)| format!("'{name}'")).collect();
        format!("The controller's audio device was not found. Available devices: {}", names.join(", ")).into()
    })
}

pub(super) fn mic(enumerator: &IMMDeviceEnumerator) -> Result<IMMDevice> {
    find_mic(&devices(enumerator, eCapture)?).cloned().ok_or_else(|| "DualSense microphone unavailable".into())
}

/// Whether the default output is the controller.
pub fn output_is_bridge() -> bool {
    let name = enumerator().and_then(|enumerator| name(&default_output(&enumerator)?));
    name.is_ok_and(|name| is_bridge(&name))
}

pub fn set_output_to_bridge(persona: HostPersonaMode) -> Result<()> {
    let device = output(&enumerator()?, persona)?;
    // SAFETY: the ID stays until it is freed below.
    unsafe {
        let policy: IPolicyConfig = CoCreateInstance(&POLICY, None, CLSCTX_ALL)?;
        let id = device.GetId()?;
        let result = [eConsole, eMultimedia].into_iter()
            .try_for_each(|role| policy.set_default_endpoint(PCWSTR(id.0), role).ok());
        CoTaskMemFree(Some(id.0.cast()));
        Ok(result?)
    }
}

#[implement(IMMNotificationClient)]
struct Listener(Arc<OwnedHandle>);

impl IMMNotificationClient_Impl for Listener_Impl {
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnDeviceAdded(&self, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnDeviceRemoved(&self, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, _: &PCWSTR) -> windows::core::Result<()> {
        if flow == eRender && role == eMultimedia {
            // SAFETY: the event lives as long as this.
            unsafe { SetEvent(handle(&*self.0)) }?;
        }
        Ok(())
    }

    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> windows::core::Result<()> {
        Ok(())
    }
}

/// Sets an event when the default output changes, until dropped.
pub(super) struct Watch(IMMDeviceEnumerator, IMMNotificationClient);

impl Watch {
    pub fn new(enumerator: &IMMDeviceEnumerator, changed: Arc<OwnedHandle>) -> Result<Self> {
        let listener: IMMNotificationClient = Listener(changed).into();
        // SAFETY: the listener is unregistered before it is dropped.
        unsafe { enumerator.RegisterEndpointNotificationCallback(&listener) }?;
        Ok(Self(enumerator.clone(), listener))
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        // SAFETY: it was registered there.
        let _ = unsafe { self.0.UnregisterEndpointNotificationCallback(&self.1) };
    }
}
