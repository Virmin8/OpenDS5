// SPDX-License-Identifier: AGPL-3.0-only
//! Running programs, their names and icons.

use super::{handle, owned, text, use_com};
use crate::Result;
use crate::processes::Process;
use base64::Engine;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::os::windows::io::OwnedHandle;
use windows::ApplicationModel::Core::AppListEntry;
use windows::Foundation::Size;
use windows::Management::Deployment::PackageManager;
use windows::Storage::Streams::DataReader;
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits, GetObjectW,
    HBITMAP, ReleaseDC,
};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAGS_AND_ATTRIBUTES, GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows::Win32::Storage::Packaging::Appx::{GetApplicationUserModelId, GetPackageFullName};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::Shell::{SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, EnumWindows, GW_OWNER, GetIconInfo, GetWindow, GetWindowTextW, GetWindowThreadProcessId, HICON,
    ICONINFO, IsWindowVisible,
};
use windows::core::{BOOL, HSTRING, PWSTR, w};

const LONGEST_PATH: usize = 32_768;
const ICON_SIZE: f32 = 32.0;

/// Can also be waited for: it is signalled when the process ends.
pub(super) fn open(process_id: u32) -> Option<OwnedHandle> {
    let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
    // SAFETY: a plain call.
    unsafe { OpenProcess(access, false, process_id) }.ok().map(owned)
}

pub(super) fn path(process: &OwnedHandle) -> Option<String> {
    let mut path = vec![0; LONGEST_PATH];
    let mut length = path.len() as u32;
    // SAFETY: `length` is the size of the buffer.
    unsafe {
        QueryFullProcessImageNameW(handle(process), PROCESS_NAME_WIN32, PWSTR(path.as_mut_ptr()), &mut length)
    }.ok()?;
    Some(String::from_utf16_lossy(&path[..length as usize])).filter(|path| !path.is_empty())
}

pub(super) fn list() -> Result<Vec<(u32, String)>> {
    let mut list = Vec::new();
    let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    // SAFETY: the entry has the size it says.
    unsafe {
        let snapshot = owned(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)?);
        let mut next = Process32FirstW(handle(&snapshot), &mut entry);
        while next.is_ok() {
            list.push((entry.th32ProcessID, text(&entry.szExeFile)));
            next = Process32NextW(handle(&snapshot), &mut entry);
        }
    }
    Ok(list)
}

pub fn running(with_path: bool) -> Vec<Process> {
    let list = list().unwrap_or_else(|error| {
        log::warn!("Listing the programs failed: {error}");
        vec![]
    });
    list.into_iter().map(|(id, name)| Process {
        name,
        started_as: None,
        path: with_path.then(|| path(&open(id)?)).flatten(),
    }).collect()
}

/// What the program's file says it is.
pub(super) fn description(path: &str) -> Option<String> {
    let file = HSTRING::from(path);
    let query = |data: &[u8], block: &HSTRING| {
        let (mut value, mut length) = (std::ptr::null_mut::<c_void>(), 0);
        // SAFETY: the result points into `data`.
        let found = unsafe { VerQueryValueW(data.as_ptr().cast(), block, &mut value, &mut length) };
        (found.as_bool() && !value.is_null() && length > 0).then_some((value.cast::<u16>(), length as usize))
    };
    // SAFETY: the buffer has the size asked for. Values are aligned in it, and
    // their length counts bytes for the languages and characters for text.
    unsafe {
        let size = GetFileVersionInfoSizeW(&file, None);
        let mut data = vec![0u8; size as usize];
        if size == 0 || GetFileVersionInfoW(&file, None, size, data.as_mut_ptr().cast()).is_err() {
            return None;
        }
        let own = query(&data, &HSTRING::from(r"\VarFileInfo\Translation")).filter(|(_, length)| *length >= 4)
            .map(|(value, _)| (value.read_unaligned(), value.add(1).read_unaligned()));
        // The usual ones when the file does not tell: US English.
        let languages = own.into_iter().chain([(0x0409, 0x04b0), (0x0409, 0x04e4)]);
        languages.into_iter().find_map(|(language, page)| {
            let block = format!(r"\StringFileInfo\{language:04x}{page:04x}\FileDescription");
            let (value, length) = query(&data, &HSTRING::from(block))?;
            let value: Vec<u16> = (0..length).map(|index| value.add(index).read_unaligned()).collect();
            Some(text(&value).trim().to_owned()).filter(|text| !text.is_empty())
        })
    }
}

struct Search {
    process_id: u32,
    title: Option<String>,
}

/// The title of the process's window.
pub(super) fn window_title(process_id: u32) -> Option<String> {
    unsafe extern "system" fn check(window: HWND, search: LPARAM) -> BOOL {
        // SAFETY: `search` is the one below, which waits for this.
        let search = unsafe { &mut *(search.0 as *mut Search) };
        let mut process_id = 0;
        let mut title = [0; 256];
        // SAFETY: plain calls; windows that are gone make them fail.
        let shown = unsafe {
            GetWindowThreadProcessId(window, Some(&mut process_id));
            process_id == search.process_id && IsWindowVisible(window).as_bool()
                && GetWindow(window, GW_OWNER).is_err()
        };
        if shown {
            // SAFETY: as above. Other programs' titles come from Windows, so
            // that one that hangs does not matter.
            let length = unsafe { GetWindowTextW(window, &mut title) };
            search.title = Some(text(&title[..length.max(0) as usize]).trim().to_owned()).filter(|title| !title.is_empty());
        }
        search.title.is_none().into()
    }
    let mut search = Search { process_id, title: None };
    // SAFETY: `check` only runs during this call. Ending early is an error.
    let _ = unsafe { EnumWindows(Some(check), LPARAM(&raw mut search as isize)) };
    search.title
}

/// What an app from the store shows.
#[derive(Clone, Default)]
pub(super) struct App {
    pub name: Option<String>,
    pub icon: Option<String>,
}

fn package_text(read: impl Fn(&mut u32, Option<PWSTR>) -> u32) -> Option<HSTRING> {
    let mut length = 0;
    read(&mut length, None);
    let mut buffer = vec![0; length as usize];
    let found = length > 0 && read(&mut length, Some(PWSTR(buffer.as_mut_ptr()))) == 0;
    found.then(|| HSTRING::from(text(&buffer)))
}

/// `None` for ordinary programs.
pub(super) fn store_app(process: &OwnedHandle) -> Option<App> {
    let process = handle(process);
    // SAFETY: the buffers have the size passed with them.
    let package = package_text(|length, buffer| unsafe { GetPackageFullName(process, length, buffer) }.0)?;
    let app = package_text(|length, buffer| unsafe { GetApplicationUserModelId(process, length, buffer) }.0);
    Some(find_app(&package, app).unwrap_or_else(|error| {
        log::info!("Windows does not tell about {package}: {error}");
        App::default()
    }))
}

fn find_app(package: &HSTRING, id: Option<HSTRING>) -> Result<App> {
    use_com();
    let package = PackageManager::new()?.FindPackageByUserSecurityIdPackageFullName(&HSTRING::new(), package)?;
    let entries: Vec<AppListEntry> = package.GetAppListEntries()?.into_iter().collect();
    let own = entries.iter().find(|entry| entry.AppUserModelId().ok() == id);
    let Some(entry) = own.or(entries.first()) else {
        return Ok(App { name: Some(package.DisplayName()?.to_string()), icon: None });
    };
    let info = entry.DisplayInfo()?;
    let icon = || -> Result<String> {
        let logo = info.GetLogo(Size { Width: ICON_SIZE, Height: ICON_SIZE })?.OpenReadAsync()?.get()?;
        let size = logo.Size()? as u32;
        let reader = DataReader::CreateDataReader(&logo)?;
        reader.LoadAsync(size)?.get()?;
        let mut png = vec![0; size as usize];
        reader.ReadBytes(&mut png)?;
        Ok(data_url(&png))
    };
    Ok(App { name: Some(info.DisplayName()?.to_string()), icon: icon().ok() })
}

fn data_url(png: &[u8]) -> String {
    format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(png))
}

/// The icon of a file as Explorer shows it.
pub(super) fn icon(path: &str) -> Option<String> {
    use_com();
    // SAFETY: the structure has the size passed with it, and the icon is
    // destroyed once.
    unsafe {
        let mut info: SHFILEINFOW = zeroed();
        let size = size_of::<SHFILEINFOW>() as u32;
        let flags = SHGFI_ICON | SHGFI_LARGEICON;
        let found = SHGetFileInfoW(&HSTRING::from(path), FILE_FLAGS_AND_ATTRIBUTES(0), Some(&mut info), size, flags);
        if found == 0 || info.hIcon.is_invalid() {
            return None;
        }
        let png = draw(info.hIcon);
        let _ = DestroyIcon(info.hIcon);
        png.map(|png| data_url(&png))
    }
}

/// An icon as a PNG file.
fn draw(icon: HICON) -> Option<Vec<u8>> {
    let mut info = ICONINFO::default();
    // SAFETY: the bitmaps are this function's to delete.
    unsafe {
        GetIconInfo(icon, &mut info).ok()?;
        // Icons without colors are not from this century.
        let pixels = (!info.hbmColor.is_invalid()).then(|| pixels(info.hbmColor)).flatten();
        let mask = self::pixels(info.hbmMask);
        let _ = DeleteObject(info.hbmColor.into());
        let _ = DeleteObject(info.hbmMask.into());
        let (width, height, mut rgba) = pixels?;
        // Old icons have a mask instead of an opacity.
        if rgba.iter().skip(3).step_by(4).all(|alpha| *alpha == 0) {
            let mask = mask.map(|(_, _, mask)| mask).filter(|mask| mask.len() == rgba.len());
            for (index, pixel) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                pixel[3] = if mask.as_ref().is_some_and(|mask| mask[index * 4] != 0) { 0 } else { 255 };
            }
        }
        encode(width, height, &rgba)
    }
}

fn encode(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    let mut file = Vec::new();
    let mut encoder = png::Encoder::new(&mut file, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header().and_then(|mut writer| writer.write_image_data(rgba)).ok()?;
    Some(file)
}

/// Width, height and colors of a bitmap.
fn pixels(bitmap: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    // SAFETY: the structures have the sizes passed with them, and the buffer
    // has room for all lines.
    unsafe {
        let mut size = BITMAP::default();
        if GetObjectW(bitmap.into(), size_of::<BITMAP>() as i32, Some((&raw mut size).cast())) == 0 {
            return None;
        }
        let (width, height) = (size.bmWidth, size.bmHeight);
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                // From top to bottom.
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = vec![0u8; usize::try_from(width * height * 4).ok()?];
        let screen = GetDC(None);
        let lines = GetDIBits(
            screen, bitmap, 0, height as u32, Some(pixels.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS,
        );
        ReleaseDC(None, screen);
        pixels.as_chunks_mut::<4>().0.iter_mut().for_each(|pixel| pixel.swap(0, 2));
        (lines == height).then_some((width as u32, height as u32, pixels))
    }
}

/// The text behind names like "@%SystemRoot%\System32\file.dll,-100".
pub(super) fn resource_text(name: &str) -> Option<String> {
    if !name.starts_with('@') {
        return Some(name.trim().to_owned()).filter(|name| !name.is_empty());
    }
    let mut buffer = [0; 512];
    // SAFETY: the buffer's size is passed with it.
    unsafe { windows::Win32::UI::Shell::SHLoadIndirectString(&HSTRING::from(name), &mut buffer, None) }.ok()?;
    Some(text(&buffer).trim().to_owned()).filter(|name| !name.is_empty())
}

/// Whether Windows' tray and taskbar are light.
pub fn light_taskbar() -> bool {
    registry_number(w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"), w!("SystemUsesLightTheme"))
        == Some(1)
}

fn registry_number(key: windows::core::PCWSTR, name: windows::core::PCWSTR) -> Option<u32> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    let (mut value, mut size) = (0u32, 4u32);
    // SAFETY: the value's size is passed with it.
    let result = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key, name, RRF_RT_REG_DWORD, None, Some((&raw mut value).cast()), Some(&mut size))
    };
    result.is_ok().then_some(value)
}

fn registry_text_in(hive: windows::Win32::System::Registry::HKEY, key: &str, name: &str) -> Option<String> {
    use windows::Win32::System::Registry::{RRF_RT_REG_SZ, RegGetValueW};
    let mut value = vec![0u16; 4_096];
    let mut size = (value.len() * 2) as u32;
    // SAFETY: the buffer's size is passed with it.
    let result = unsafe {
        RegGetValueW(
            hive, &HSTRING::from(key), &HSTRING::from(name), RRF_RT_REG_SZ, None,
            Some(value.as_mut_ptr().cast()), Some(&mut size),
        )
    };
    result.is_ok().then(|| text(&value))
}

/// Text from the user's part of the registry.
pub fn registry_text(key: &str, name: &str) -> Option<String> {
    registry_text_in(windows::Win32::System::Registry::HKEY_CURRENT_USER, key, name)
}

/// The name of this Windows and its version, as in "10.0.22631".
pub fn system() -> (String, String) {
    const FIRST_BUILD_OF_11: u32 = 22_000;
    let value = |name: &str| {
        let key = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
        registry_text_in(windows::Win32::System::Registry::HKEY_LOCAL_MACHINE, key, name)
    };
    let build = value("CurrentBuildNumber").unwrap_or_default();
    let mut name = value("ProductName").unwrap_or_else(|| "Windows".into());
    if build.parse().is_ok_and(|build: u32| build >= FIRST_BUILD_OF_11) {
        // Windows 11 still calls itself 10 there.
        name = name.replace("Windows 10", "Windows 11");
    }
    (name, format!("10.0.{build}"))
}

/// Groups the app's windows and notifications under its shortcut.
pub fn set_app_id(id: &str) {
    use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
    // SAFETY: a plain call.
    if let Err(error) = unsafe { SetCurrentProcessExplicitAppUserModelID(&HSTRING::from(id)) } {
        log::warn!("Windows did not take the app's ID: {error}");
    }
}

/// `None` removes the value.
pub fn set_registry_text(key: &str, name: &str, value: Option<&str>) -> Result<()> {
    use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegSetKeyValueW};
    let (key, name) = (HSTRING::from(key), HSTRING::from(name));
    // SAFETY: the text's size includes its final zero.
    let result = unsafe {
        match value {
            Some(value) => {
                let value: Vec<u16> = value.encode_utf16().chain([0]).collect();
                RegSetKeyValueW(HKEY_CURRENT_USER, &key, &name, REG_SZ.0, Some(value.as_ptr().cast()), (value.len() * 2) as u32)
            }
            None => match RegDeleteKeyValueW(HKEY_CURRENT_USER, &key, &name) {
                ERROR_FILE_NOT_FOUND => return Ok(()),
                result => result,
            },
        }
    };
    Ok(result.ok()?)
}

/// Whether Windows knows a service of this name.
pub fn service_exists(name: &str) -> bool {
    use windows::Win32::System::Services::{
        CloseServiceHandle, OpenSCManagerW, OpenServiceW, SC_MANAGER_CONNECT, SERVICE_QUERY_STATUS,
    };
    // SAFETY: each handle is closed once.
    unsafe {
        let Ok(manager) = OpenSCManagerW(None, None, SC_MANAGER_CONNECT) else { return false };
        let service = OpenServiceW(manager, &HSTRING::from(name), SERVICE_QUERY_STATUS);
        let exists = service.is_ok();
        if let Ok(service) = service {
            let _ = CloseServiceHandle(service);
        }
        let _ = CloseServiceHandle(manager);
        exists
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_program() {
        let id = std::process::id();
        let own = path(&open(id).unwrap()).unwrap();
        assert!(own.eq_ignore_ascii_case(&std::env::current_exe().unwrap().to_string_lossy()), "{own}");
        let name = own.rsplit('\\').next().unwrap();
        assert!(list().unwrap().iter().any(|(process, exe)| *process == id && exe.eq_ignore_ascii_case(name)));
        assert!(running(true).iter().any(|process| process.path.as_deref() == Some(&own)));
        assert!(store_app(&open(id).unwrap()).is_none());
        assert_eq!(window_title(id), None);
        assert!(open(3).is_none());
    }

    #[test]
    fn names_and_icons() {
        let system = std::env::var("SystemRoot").unwrap();
        let library = format!(r"{system}\system32\kernel32.dll");
        assert!(description(&library).is_some_and(|text| !text.is_empty()));
        assert_eq!(description(r"C:\nothing.exe"), None);
        let program = format!(r"{system}\system32\notepad.exe");
        let icon = icon(&program).unwrap();
        let png = base64::engine::general_purpose::STANDARD.decode(icon.split_once(',').unwrap().1).unwrap();
        assert!(png.starts_with(b"\x89PNG"));
        assert_eq!(resource_text("Game "), Some("Game".into()));
        assert_eq!(resource_text("@nothing.dll,-1"), None);
    }

    #[test]
    fn registry() {
        let key = format!(r"Software\OpenDS5 test {}", std::process::id());
        assert_eq!(registry_text(&key, "a"), None);
        set_registry_text(&key, "a", None).unwrap();
        set_registry_text(&key, "a", Some("ä \"b\"")).unwrap();
        assert_eq!(registry_text(&key, "a").as_deref(), Some("ä \"b\""));
        set_registry_text(&key, "a", None).unwrap();
        assert_eq!(registry_text(&key, "a"), None);
        assert!(!service_exists("OpenDS5 has no such service"));
        // SAFETY: a plain call.
        let _ = unsafe {
            windows::Win32::System::Registry::RegDeleteKeyW(
                windows::Win32::System::Registry::HKEY_CURRENT_USER, &HSTRING::from(key),
            )
        };
    }
}
