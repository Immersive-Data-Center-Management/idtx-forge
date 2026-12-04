//! CPAL's WASAPI, Core Audio/RemoteIO and Android AAudio backends. CPAL owns the
//! native callbacks; this adapter owns only worker-side enumeration and streams.
use super::*;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::hash::{Hash, Hasher};

pub(crate) struct NativeBackend {
    devices: Vec<(u64, u32, cpal::Device)>,
    input: Option<cpal::Stream>,
    output: Option<cpal::Stream>,
    truncated: bool,
}
impl NativeBackend {
    pub fn new() -> Self { Self { devices: Vec::new(), input: None, output: None, truncated: false } }
}
fn error(error: cpal::Error) -> ErrorCode {
    match error.kind() {
        cpal::ErrorKind::PermissionDenied => ErrorCode::PermissionDenied,
        cpal::ErrorKind::DeviceBusy => ErrorCode::Busy,
        cpal::ErrorKind::DeviceNotAvailable | cpal::ErrorKind::HostUnavailable => ErrorCode::Unavailable,
        cpal::ErrorKind::UnsupportedConfig => ErrorCode::UnsupportedFormat,
        cpal::ErrorKind::UnsupportedOperation => ErrorCode::Unsupported,
        cpal::ErrorKind::StreamInvalidated | cpal::ErrorKind::DeviceChanged => ErrorCode::Interrupted,
        cpal::ErrorKind::ResourceExhausted => ErrorCode::SizeLimit,
        _ => ErrorCode::Io,
    }
}
fn identity(device: &cpal::Device, direction: u32) -> Result<u64> {
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    device.id().map_err(error)?.hash(&mut hash); direction.hash(&mut hash);
    Ok(hash.finish().max(1))
}
impl DeviceBackend for NativeBackend {
    fn devices(&mut self) -> Result<Vec<AudioDeviceInfo>> {
        let host = cpal::default_host();
        let mut devices = Vec::new();
        let mut truncated = false;
        self.devices.clear();
        for direction in [INPUT, OUTPUT] {
            let default = if direction == INPUT { host.default_input_device() } else { host.default_output_device() };
            let mut list = if direction == INPUT { host.input_devices().map_err(error)?.take(MAX_DEVICES / 2 + 1).collect::<Vec<_>>() }
                else { host.output_devices().map_err(error)?.take(MAX_DEVICES / 2 + 1).collect::<Vec<_>>() };
            truncated |= list.len() > MAX_DEVICES / 2;
            list.truncate(MAX_DEVICES / 2);
            // A large device inventory must never hide the mandatory default.
            if let Some(default) = &default && !list.contains(default) {
                if list.len() == MAX_DEVICES / 2 { list.pop(); truncated = true; }
                list.insert(0, default.clone());
            }
            for device in list {
                let id = identity(&device, direction)?;
                let name = device.to_string();
                let mut length = name.len().min(96);
                while !name.is_char_boundary(length) { length -= 1; }
                let mut record = AudioDeviceInfo { id, direction, label_len: length as u32,
                    flags: DEVICE_AVAILABLE | if default.as_ref() == Some(&device) { DEVICE_DEFAULT } else { 0 }
                        | if cfg!(target_os = "visionos") { DEVICE_SYSTEM_ROUTED } else { DEVICE_SELECTABLE },
                    ..Default::default() };
                record.label[..length].copy_from_slice(&name.as_bytes()[..length]);
                devices.push(record);
                self.devices.push((id, direction, device));
            }
        }
        self.truncated = truncated;
        Ok(devices)
    }
    fn discovery_truncated(&self) -> bool { self.truncated }
    fn permission(&mut self, request: bool) -> u32 { platform::microphone_permission(request) }
    fn open(&mut self, direction: u32, selected: u64, mut port: DevicePort) -> Result<(AudioFormat, u64)> {
        platform::prepare_session(direction == INPUT || self.input.is_some())?;
        let host = cpal::default_host();
        let device = if selected == 0 {
            if direction == INPUT { host.default_input_device() } else { host.default_output_device() }
        } else if cfg!(target_os = "visionos") { return Err(ErrorCode::Unsupported); }
        else { self.devices.iter().find(|(id, d, _)| *id == selected && *d == direction).map(|(_, _, d)| d.clone()) }
            .ok_or(ErrorCode::Unavailable)?;
        let id = identity(&device, direction)?;
        let default = if direction == INPUT { device.default_input_config() } else { device.default_output_config() }.map_err(error)?;
        let format = AudioFormat { sample_rate: default.sample_rate(), channels: u32::from(default.channels()),
            layout: if default.channels() == 1 { LAYOUT_MONO } else { LAYOUT_STEREO },
            representation: match default.sample_format() {
                cpal::SampleFormat::F32 => PCM_F32, cpal::SampleFormat::I16 => PCM_I16,
                _ => return Err(ErrorCode::UnsupportedFormat),
            } };
        if !format.is_valid() { return Err(ErrorCode::UnsupportedFormat); }
        let failed = port.failure_callback();
        let config = default.config();
        let stream = if direction == INPUT {
            device.build_input_stream_raw(config, default.sample_format(), move |data, info| {
                let time = info.timestamp();
                let timestamp = port.clock_ns().saturating_sub(time.callback.duration_since(time.capture).as_nanos() as u64);
                let bytes = if format.representation == PCM_F32 {
                    bytemuck::cast_slice(data.as_slice::<f32>().unwrap_or(&[]))
                } else { bytemuck::cast_slice(data.as_slice::<i16>().unwrap_or(&[])) };
                port.capture(bytes, format, timestamp);
            }, move |e| failed(error(e)), Some(Duration::from_secs(2)))
        } else {
            device.build_output_stream_raw(config, default.sample_format(), move |data, info| {
                let time = info.timestamp();
                let timestamp = port.clock_ns().saturating_add(time.playback.duration_since(time.callback).as_nanos() as u64);
                let bytes = if format.representation == PCM_F32 {
                    bytemuck::cast_slice_mut(data.as_slice_mut::<f32>().unwrap_or(&mut []))
                } else { bytemuck::cast_slice_mut(data.as_slice_mut::<i16>().unwrap_or(&mut [])) };
                port.playback(bytes, format, timestamp);
            }, move |e| failed(error(e)), Some(Duration::from_secs(2)))
        }.map_err(error)?;
        stream.play().map_err(error)?;
        if direction == INPUT { self.input = Some(stream); } else { self.output = Some(stream); }
        Ok((format, id))
    }
    fn close(&mut self, direction: u32) {
        // CPAL quiescence/destruction can wait: only this control worker owns it.
        if direction == INPUT { self.input = None; } else { self.output = None; }
    }
}
