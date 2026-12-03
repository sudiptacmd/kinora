//! Audio device enumeration and lookup (Watch Together v2, section 8.3).
//!
//! Ids are cpal [`DeviceId`](cpal::DeviceId) strings (`host:device`), which are stable where the
//! platform provides stable ids. Saved settings store the id and the name; [`resolve_id_or_name`]
//! accepts either, so a device whose id changed (e.g. a different USB port) is still found by
//! name.

use cpal::traits::{DeviceTrait, HostTrait};
use kinora_core::rt::{DeviceInfo, DeviceKind};

use crate::error::{AudioError, Result};

fn describe(
    device: &cpal::Device,
    kind: DeviceKind,
    default_id: Option<&str>,
) -> Option<DeviceInfo> {
    let name = device.description().ok()?.name().to_string();
    let id = device
        .id()
        .map(|i| i.to_string())
        .unwrap_or_else(|_| name.clone());
    Some(DeviceInfo {
        is_default: default_id == Some(id.as_str()),
        id,
        name,
        kind,
    })
}

fn device_id_string(device: &cpal::Device) -> Option<String> {
    device.id().ok().map(|i| i.to_string())
}

/// Output devices, default first.
pub fn list_output_devices() -> Result<Vec<DeviceInfo>> {
    let host = cpal::default_host();
    let default_id = host
        .default_output_device()
        .and_then(|d| device_id_string(&d));
    let mut out: Vec<DeviceInfo> = host
        .output_devices()?
        .filter_map(|d| describe(&d, DeviceKind::Output, default_id.as_deref()))
        .collect();
    out.sort_by_key(|d| !d.is_default);
    Ok(out)
}

/// Input devices (microphones), default first.
pub fn list_input_devices() -> Result<Vec<DeviceInfo>> {
    let host = cpal::default_host();
    let default_id = host
        .default_input_device()
        .and_then(|d| device_id_string(&d));
    let mut out: Vec<DeviceInfo> = host
        .input_devices()?
        .filter_map(|d| describe(&d, DeviceKind::Input, default_id.as_deref()))
        .collect();
    out.sort_by_key(|d| !d.is_default);
    Ok(out)
}

/// Pick the entry matching `wanted` by id first, then by exact name.
pub fn resolve_id_or_name<'a>(list: &'a [DeviceInfo], wanted: &str) -> Option<&'a DeviceInfo> {
    list.iter()
        .find(|d| d.id == wanted)
        .or_else(|| list.iter().find(|d| d.name == wanted))
}

fn find_device(wanted: &str, output: bool) -> Result<cpal::Device> {
    let host = cpal::default_host();
    if let Ok(id) = wanted.parse::<cpal::DeviceId>()
        && let Some(d) = host.device_by_id(&id)
    {
        return Ok(d);
    }
    let devices = if output {
        host.output_devices()?.collect::<Vec<_>>()
    } else {
        host.input_devices()?.collect::<Vec<_>>()
    };
    devices
        .into_iter()
        .find(|d| d.description().is_ok_and(|n| n.name() == wanted))
        .ok_or_else(|| AudioError::DeviceNotFound(wanted.to_string()))
}

/// Look up an output device by saved id or name.
pub fn find_output_device(wanted: &str) -> Result<cpal::Device> {
    find_device(wanted, true)
}

/// Look up an input device by saved id or name.
pub fn find_input_device(wanted: &str) -> Result<cpal::Device> {
    find_device(wanted, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(id: &str, name: &str) -> DeviceInfo {
        DeviceInfo {
            id: id.into(),
            name: name.into(),
            kind: DeviceKind::Output,
            is_default: false,
        }
    }

    #[test]
    fn resolves_by_id_then_name() {
        let l = [info("alsa:1", "Speakers"), info("alsa:2", "Headset")];
        assert_eq!(resolve_id_or_name(&l, "alsa:2").unwrap().name, "Headset");
        assert_eq!(resolve_id_or_name(&l, "Speakers").unwrap().id, "alsa:1");
        assert!(resolve_id_or_name(&l, "nope").is_none());
    }

    /// Enumeration must not panic on machines without audio (CI).
    #[test]
    fn listing_does_not_panic() {
        let _ = list_output_devices();
        let _ = list_input_devices();
    }

    #[test]
    fn missing_device_is_an_error() {
        assert!(matches!(
            find_output_device("definitely-not-a-device"),
            Err(AudioError::DeviceNotFound(_)) | Err(AudioError::Backend(_))
        ));
    }
}
