// SPDX-License-Identifier: AGPL-3.0-only
//! Pairs a controller that is in pairing mode, or forgets a paired one.

use super::use_com;
use crate::Result;
use crate::pairing::{Outcome, Stage};
use std::collections::HashMap;
use std::sync::mpsc::channel;
use std::thread;
use std::time::{Duration, Instant};
use windows::Devices::Bluetooth::BluetoothDevice;
use windows::Devices::Enumeration::{
    DeviceInformation, DeviceInformationKind, DeviceInformationUpdate, DevicePairingKinds,
    DevicePairingProtectionLevel, DevicePairingRequestedEventArgs, DevicePairingResultStatus,
    DeviceUnpairingResultStatus, DeviceWatcher,
};
use windows::Foundation::{IPropertyValue, TypedEventHandler};
use windows::core::{HSTRING, Interface, RuntimeType};
use windows_collections::IIterable;
use windows_future::{AsyncStatus, IAsyncOperation};

const SEARCH_TIMEOUT: Duration = Duration::from_secs(60);
const PAIR_TIMEOUT: Duration = Duration::from_secs(60);
const LIST_TIMEOUT: Duration = Duration::from_secs(10);
const UNPAIR_TIMEOUT: Duration = Duration::from_secs(15);
const POLL: Duration = Duration::from_millis(50);
const DEFAULT_NAME: &str = "Wireless Controller";
/// Unpaired devices of classic Bluetooth.
const QUERY: &str = concat!(
    "System.Devices.Aep.ProtocolId:=\"{e0cbf06c-cd8b-4647-bb8a-263b43f0f974}\" AND ",
    "System.Devices.Aep.IsPaired:=System.StructuredQueryType.Boolean#False",
);
const ADDRESS: &str = "System.Devices.Aep.DeviceAddress";
const PRESENT: &str = "System.Devices.Aep.IsPresent";
const SIGNAL: &str = "System.Devices.Aep.SignalStrength";

/// `None` when it took too long or `cancelled`.
fn wait<T: RuntimeType>(
    operation: &IAsyncOperation<T>, limit: Duration, cancelled: &dyn Fn() -> bool,
) -> windows::core::Result<Option<T>> {
    let deadline = Instant::now() + limit;
    while operation.Status()? == AsyncStatus::Started {
        if cancelled() || Instant::now() >= deadline {
            operation.Cancel()?;
            return Ok(None);
        }
        thread::sleep(POLL);
    }
    operation.GetResults().map(Some)
}

fn property(device: &DeviceInformation, name: &str) -> Option<IPropertyValue> {
    device.Properties().ok()?.Lookup(&HSTRING::from(name)).ok()?.cast().ok()
}

fn is_controller(name: &str) -> bool {
    let name = name.to_lowercase();
    name.contains("wireless controller") || name.contains("dualsense")
}

/// Windows also lists controllers it was told to forget. Those have no signal
/// strength, and pairing them fails.
fn can_be_paired(device: &DeviceInformation) -> bool {
    device.Name().is_ok_and(|name| is_controller(&name.to_string()))
        && property(device, SIGNAL).is_some()
        && property(device, PRESENT).and_then(|present| present.GetBoolean().ok()) != Some(false)
}

/// As in "4C:B9:9B:BA:7C:9B", or as it was when it is no address.
fn normalize(address: &str) -> String {
    let digits: Vec<_> = address.chars().filter(char::is_ascii_hexdigit).map(|c| c.to_ascii_uppercase()).collect();
    if digits.len() != 12 {
        return address.to_uppercase();
    }
    digits.chunks(2).map(|pair| pair.iter().collect::<String>()).collect::<Vec<_>>().join(":")
}

/// "Bluetooth#Bluetooth00:1a:7d:da:71:03-4c:b9:9b:ba:7c:9b" ends with the
/// controller's address.
fn address_in(id: &str) -> Option<String> {
    id.rsplit_once('-').map(|(_, address)| normalize(address))
}

fn search(cancelled: &dyn Fn() -> bool) -> Result<Option<DeviceInformation>> {
    enum News {
        Added(DeviceInformation),
        Updated(DeviceInformationUpdate),
    }
    let properties = [ADDRESS, "System.Devices.Aep.IsPaired", PRESENT, SIGNAL].map(HSTRING::from);
    let watcher = DeviceInformation::CreateWatcherWithKindAqsFilterAndAdditionalProperties(
        &HSTRING::from(QUERY), &IIterable::from(properties.to_vec()), DeviceInformationKind::AssociationEndpoint,
    )?;
    let (sender, news) = channel();
    let added = sender.clone();
    watcher.Added(&TypedEventHandler::<DeviceWatcher, DeviceInformation>::new(move |_, device| {
        let _ = added.send(News::Added(device.ok()?.clone()));
        Ok(())
    }))?;
    // Names and signal strengths can arrive after the device does.
    watcher.Updated(&TypedEventHandler::<DeviceWatcher, DeviceInformationUpdate>::new(move |_, update| {
        let _ = sender.send(News::Updated(update.ok()?.clone()));
        Ok(())
    }))?;
    watcher.Start()?;
    let deadline = Instant::now() + SEARCH_TIMEOUT;
    let mut seen = HashMap::new();
    let mut found = None;
    while found.is_none() && !cancelled() && Instant::now() < deadline {
        let device = match news.recv_timeout(POLL) {
            Ok(News::Added(device)) => {
                seen.insert(device.Id()?, device.clone());
                device
            }
            Ok(News::Updated(update)) => {
                let Some(device) = seen.get(&update.Id()?) else { continue };
                device.Update(&update)?;
                device.clone()
            }
            Err(_) => continue,
        };
        found = Some(device).filter(can_be_paired);
    }
    // It may have stopped by itself.
    let _ = watcher.Stop();
    Ok(found)
}

fn address(device: &DeviceInformation, cancelled: &dyn Fn() -> bool) -> Option<String> {
    let told = property(device, ADDRESS).and_then(|address| address.GetString().ok());
    if let Some(address) = told.filter(|address| !address.is_empty()) {
        return Some(normalize(&address.to_string()));
    }
    let operation = BluetoothDevice::FromIdAsync(&device.Id().ok()?).ok()?;
    let address = wait(&operation, LIST_TIMEOUT, cancelled).ok()??.BluetoothAddress().ok()?;
    Some(normalize(&format!("{address:012x}")))
}

fn status_name(status: DevicePairingResultStatus) -> String {
    match status {
        DevicePairingResultStatus::AuthenticationFailure => "AuthenticationFailure".into(),
        DevicePairingResultStatus::AuthenticationTimeout => "AuthenticationTimeout".into(),
        DevicePairingResultStatus::ConnectionRejected => "ConnectionRejected".into(),
        DevicePairingResultStatus::NotReadyToPair => "NotReadyToPair".into(),
        DevicePairingResultStatus::Failed => "Failed".into(),
        status => format!("code {}", status.0),
    }
}

fn try_to_pair(cancelled: &dyn Fn() -> bool, progress: &mut dyn FnMut(Stage)) -> Result<Outcome> {
    use_com();
    progress(Stage::Searching);
    let Some(device) = search(cancelled)? else {
        return Ok(Outcome::Failed(
            "No controller found. Hold PS and Create until the light bar flashes quickly, then try again. \
             If it was paired with Windows before, forget it first.".into(),
        ));
    };

    progress(Stage::Pairing);
    let pairing = device.Pairing()?.Custom()?;
    // The DualSense has nothing to show or type.
    pairing.PairingRequested(&TypedEventHandler::new(move |_, request: windows::core::Ref<'_, DevicePairingRequestedEventArgs>| {
        request.ok()?.Accept()
    }))?;
    let kinds = DevicePairingKinds::ConfirmOnly | DevicePairingKinds::ConfirmPinMatch
        | DevicePairingKinds::DisplayPin | DevicePairingKinds::ProvidePin;
    let operation = pairing.PairWithProtectionLevelAsync(kinds, DevicePairingProtectionLevel::None)?;
    let status = match wait(&operation, PAIR_TIMEOUT, cancelled)? {
        Some(result) => result.Status()?,
        None => DevicePairingResultStatus::AuthenticationTimeout,
    };
    if ![DevicePairingResultStatus::Paired, DevicePairingResultStatus::AlreadyPaired].contains(&status) {
        let status = status_name(status);
        return Ok(Outcome::Failed(format!("Pairing failed ({status}). Put the controller back in pairing mode and try again.")));
    }
    let name = device.Name()?.to_string();
    Ok(match address(&device, cancelled) {
        Some(address) => Outcome::Paired {
            address,
            name: if name.trim().is_empty() { DEFAULT_NAME.into() } else { name },
        },
        None => Outcome::Failed("Paired, but Windows did not report the controller's address. Attach it from the list.".into()),
    })
}

pub fn pair(cancelled: &dyn Fn() -> bool, progress: &mut dyn FnMut(Stage)) -> Outcome {
    let outcome = try_to_pair(cancelled, progress).unwrap_or_else(|error| Outcome::Failed(error.to_string()));
    // A controller that is paired by now is worth telling.
    if cancelled() && !matches!(outcome, Outcome::Paired { .. }) { Outcome::Cancelled } else { outcome }
}

/// Removes a controller from Windows' pairings; it may be gone already.
pub fn forget(address: &str) -> std::result::Result<(), String> {
    try_to_forget(&normalize(address)).map_err(|error| error.to_string())
}

fn try_to_forget(address: &str) -> Result<()> {
    const NO_ANSWER: &str = "Windows did not respond. Remove the controller in Settings > Bluetooth & devices.";
    use_com();
    let query = BluetoothDevice::GetDeviceSelectorFromPairingState(true)?;
    let operation = DeviceInformation::FindAllAsyncAqsFilter(&query)?;
    let paired = wait(&operation, LIST_TIMEOUT, &|| false)?.ok_or(NO_ANSWER)?;
    let device = paired.into_iter().find(|device| {
        device.Id().ok().and_then(|id| address_in(&id.to_string())).as_deref() == Some(address)
    });
    let Some(device) = device else { return Ok(()) };
    let result = wait(&device.Pairing()?.UnpairAsync()?, UNPAIR_TIMEOUT, &|| false)?.ok_or(NO_ANSWER)?;
    match result.Status()? {
        DeviceUnpairingResultStatus::Unpaired | DeviceUnpairingResultStatus::AlreadyUnpaired => Ok(()),
        status => Err(format!("Windows could not forget the controller (code {}).", status.0).into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        let id = "Bluetooth#Bluetooth00:1a:7d:da:71:03-4c:b9:9b:ba:7c:9b";
        assert_eq!(address_in(id).as_deref(), Some("4C:B9:9B:BA:7C:9B"));
        assert_eq!(address_in("Bluetooth"), None);
        assert_eq!(normalize("4cb99bba7c9b"), "4C:B9:9B:BA:7C:9B");
        assert_eq!(normalize("abc"), "ABC");
        assert!(is_controller("DualSense Edge") && is_controller("Wireless Controller") && !is_controller("Headset"));
    }
}
