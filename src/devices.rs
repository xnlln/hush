//! Finding microphones and the VB-CABLE virtual cable.

use windows::Win32::Devices::FunctionDiscovery::{
    PKEY_Device_FriendlyName, PKEY_DeviceInterface_FriendlyName,
};
use windows::Win32::Foundation::{CloseHandle, PROPERTYKEY};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, STGM_READ};
use windows::core::{HSTRING, Interface, Result};

#[derive(Clone, Debug)]
pub struct Endpoint {
    pub id: String,
    /// "Microphone (USB Audio)"
    pub name: String,
    /// Adapter part only, shared by both ends of a virtual cable.
    pub adapter: String,
}

impl Endpoint {
    pub fn is_cable(&self) -> bool {
        is_cable_name(&self.adapter) || is_cable_name(&self.name)
    }
}

fn is_cable_name(s: &str) -> bool {
    let s = s.to_lowercase();
    s.contains("vb-audio") && s.contains("cable")
}

pub fn enumerator() -> Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

fn describe(dev: &IMMDevice) -> Result<Endpoint> {
    unsafe {
        let raw = dev.GetId()?;
        let id = raw.to_string().unwrap_or_default();
        CoTaskMemFree(Some(raw.0 as *const _));
        let store = dev.OpenPropertyStore(STGM_READ)?;
        let get = |key: &PROPERTYKEY| store.GetValue(key).map(|v| v.to_string()).unwrap_or_default();
        Ok(Endpoint {
            id,
            name: get(&PKEY_Device_FriendlyName),
            adapter: get(&PKEY_DeviceInterface_FriendlyName),
        })
    }
}

/// Every connected and enabled device in one direction.
pub fn list(en: &IMMDeviceEnumerator, flow: EDataFlow) -> Vec<Endpoint> {
    unsafe {
        let Ok(all) = en.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) else { return vec![] };
        (0..all.GetCount().unwrap_or(0))
            .filter_map(|i| all.Item(i).ok().and_then(|d| describe(&d).ok()))
            .collect()
    }
}

pub fn open(en: &IMMDeviceEnumerator, id: &str) -> Result<IMMDevice> {
    unsafe { en.GetDevice(&HSTRING::from(id)) }
}

/// The Windows default, skipping the cable: installing VB-CABLE often makes it
/// the default device, and reading our own output would be a feedback loop.
fn real_default(en: &IMMDeviceEnumerator, flow: EDataFlow, all: &[Endpoint]) -> Option<Endpoint> {
    [eCommunications, eConsole]
        .into_iter()
        .filter_map(|role| unsafe { en.GetDefaultAudioEndpoint(flow, role).ok() })
        .filter_map(|d| describe(&d).ok())
        .find(|e| !e.is_cable())
        .or_else(|| all.iter().find(|e| !e.is_cable()).cloned())
}

/// The chosen mic if it's plugged in, otherwise the default one.
pub fn pick_mic(en: &IMMDeviceEnumerator, wanted: &str) -> Option<Endpoint> {
    let all = list(en, eCapture);
    all.iter()
        .find(|e| e.id == wanted && !e.is_cable())
        .cloned()
        .or_else(|| real_default(en, eCapture, &all))
}

pub fn pick_headphones(en: &IMMDeviceEnumerator) -> Option<Endpoint> {
    real_default(en, eRender, &list(en, eRender))
}

/// The cable's (input, output) ends. Newer versions also expose a 16-channel
/// input, which is only used if it's the only one.
pub fn find_cable(en: &IMMDeviceEnumerator) -> Option<(Endpoint, Endpoint)> {
    let input = list(en, eRender)
        .into_iter()
        .filter(Endpoint::is_cable)
        .min_by_key(|e| e.name.to_lowercase().contains("16"))?;
    let outs: Vec<_> = list(en, eCapture).into_iter().filter(Endpoint::is_cable).collect();
    let output = outs.iter().find(|e| e.adapter == input.adapter).or(outs.first())?.clone();
    Some((input, output))
}

/// Reports whether any program is recording from an endpoint.
pub struct Listeners(IAudioSessionManager2);

impl Listeners {
    pub fn new(en: &IMMDeviceEnumerator, id: &str) -> Result<Self> {
        Ok(Self(unsafe { open(en, id)?.Activate(CLSCTX_ALL, None)? }))
    }

    pub fn any(&self) -> Result<bool> {
        Ok(self.count()? > 0)
    }

    pub fn count(&self) -> Result<usize> {
        let mut n = 0;
        unsafe {
            let sessions = self.0.GetSessionEnumerator()?;
            for i in 0..sessions.GetCount()? {
                let s = sessions.GetSession(i)?;
                if s.GetState()? == AudioSessionStateActive && process_alive(&s) {
                    n += 1;
                }
            }
            Ok(n)
        }
    }
}

/// A crashed program can leave its session marked active for a while.
fn process_alive(s: &IAudioSessionControl) -> bool {
    use windows::Win32::Foundation::{ERROR_INVALID_PARAMETER, WAIT_TIMEOUT};
    use windows::Win32::System::Threading::*;
    unsafe {
        let Ok(pid) = s.cast::<IAudioSessionControl2>().and_then(|s| s.GetProcessId()) else {
            return true;
        };
        match OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            Ok(h) => {
                let alive = WaitForSingleObject(h, 0) == WAIT_TIMEOUT;
                let _ = CloseHandle(h);
                alive
            }
            // Access denied means it exists; an unknown pid means it's gone.
            Err(e) => e.code() != ERROR_INVALID_PARAMETER.to_hresult(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::is_cable_name;

    #[test]
    fn recognises_only_the_cable() {
        assert!(is_cable_name("VB-Audio Virtual Cable"));
        assert!(is_cable_name("CABLE Output (VB-Audio Virtual Cable)"));
        assert!(!is_cable_name("Realtek USB2.0 Audio"));
        assert!(!is_cable_name("VB-Audio VoiceMeeter VAIO"));
    }
}
