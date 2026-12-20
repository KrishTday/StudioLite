use std::collections::BTreeSet;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Media::Audio::{
    eCapture, eRender, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};

#[derive(Debug, Clone)]
pub struct AudioDeviceInfo {
    pub id: String,
    pub name: String,
    #[allow(dead_code)]
    pub is_render: bool,
}

pub fn enumerate_audio_devices(is_render: bool) -> Vec<AudioDeviceInfo> {
    let mut out = Vec::new();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let Ok(enumerator): Result<IMMDeviceEnumerator, _> =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
        else {
            return out;
        };

        let flow = if is_render { eRender } else { eCapture };
        let Ok(collection) = enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) else {
            return out;
        };

        let count = collection.GetCount().unwrap_or(0);
        for i in 0..count {
            let Ok(device) = collection.Item(i) else {
                continue;
            };
            if let Some(info) = device_info(&device, is_render) {
                out.push(info);
            }
        }
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

unsafe fn device_info(device: &IMMDevice, is_render: bool) -> Option<AudioDeviceInfo> {
    let id_pwstr = device.GetId().ok()?;
    let id = id_pwstr.to_string().ok()?;
    CoTaskMemFree(Some(id_pwstr.as_ptr() as *const _));

    let name = device
        .OpenPropertyStore(STGM_READ)
        .ok()
        .and_then(|store| store.GetValue(&PKEY_Device_FriendlyName).ok())
        .and_then(|pv| {
            let s = PropVariantToStringAlloc(&pv).ok()?;
            let text = s.to_string().ok();
            CoTaskMemFree(Some(s.as_ptr() as *const _));
            text
        })
        .unwrap_or_else(|| "Unknown Audio Device".to_string());

    Some(AudioDeviceInfo {
        id,
        name,
        is_render,
    })
}

/// Enumerate deduplicated executable names of currently running processes for per-app audio capture.
pub fn enumerate_running_processes() -> Vec<String> {
    let mut names = BTreeSet::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return Vec::new();
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let nul = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = OsString::from_wide(&entry.szExeFile[..nul])
                    .to_string_lossy()
                    .to_string();
                if !name.is_empty()
                    && !name.eq_ignore_ascii_case("svchost.exe")
                    && !name.eq_ignore_ascii_case("System")
                    && !name.eq_ignore_ascii_case("Registry")
                    && !name.eq_ignore_ascii_case("[System Process]")
                {
                    names.insert(name);
                }
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    names.into_iter().collect()
}

#[inline]
fn utf16_eq_ignore_ascii_case(a: &[u16], b: &[u16]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    for (&ca, &cb) in a.iter().zip(b.iter()) {
        let la = if (b'A' as u16..=b'Z' as u16).contains(&ca) {
            ca + 32
        } else {
            ca
        };
        let lb = if (b'A' as u16..=b'Z' as u16).contains(&cb) {
            cb + 32
        } else {
            cb
        };
        if la != lb {
            return false;
        }
    }
    true
}

pub fn find_pid_by_process_name(target_name: &str) -> Option<u32> {
    // Pre-encode target once (0 heap allocations inside the 250-process ToolHelp loop!)
    let target_wide: Vec<u16> = target_name.encode_utf16().collect();
    if target_wide.is_empty() {
        return None;
    }
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut found = None;
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                if entry.th32ProcessID != 0 {
                    let nul = entry
                        .szExeFile
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(entry.szExeFile.len());
                    if utf16_eq_ignore_ascii_case(&entry.szExeFile[..nul], &target_wide) {
                        found = Some(entry.th32ProcessID);
                        break;
                    }
                }
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
        found
    }
}
