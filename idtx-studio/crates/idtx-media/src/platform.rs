//! OS permission/session bridges. Requests publish asynchronously; no renderer
//! round-trip to a main actor. System-routed platforms advertise that limitation.
use crate::{abi::*, Result};
use std::sync::atomic::{AtomicU32, Ordering};
static SUSPENDED: AtomicU32 = AtomicU32::new(0);
#[cfg(all(feature = "native", any(target_os = "macos", target_os = "visionos")))]
static PERMISSION_PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub fn set_suspended(suspended: bool) { set_reason(1, suspended); }
/// Independent lifecycle sources cannot resume each other's interruption.
pub fn set_reason(reason: u32, suspended: bool) {
    if suspended { SUSPENDED.fetch_or(reason, Ordering::Release); }
    else { SUSPENDED.fetch_and(!reason, Ordering::Release); }
}
pub fn suspended() -> bool { SUSPENDED.load(Ordering::Acquire) != 0 }

#[cfg(all(feature = "native", target_os = "visionos"))]
use crate::ErrorCode;

#[cfg(all(feature = "native", target_os = "macos"))]
pub fn microphone_permission(request: bool) -> u32 {
    use objc2_av_foundation::{AVCaptureDevice, AVAuthorizationStatus, AVMediaTypeAudio};
    // SAFETY: AVFoundation's authorization class methods are thread-safe; its
    // completion block captures no renderer/guest state and is retained by OS.
    unsafe {
        let Some(media) = AVMediaTypeAudio else { return PERMISSION_UNKNOWN };
        let status = AVCaptureDevice::authorizationStatusForMediaType(media);
        if request && status == AVAuthorizationStatus::NotDetermined
            && PERMISSION_PENDING.compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
            let block = block2::RcBlock::new(|_: objc2::runtime::Bool| { PERMISSION_PENDING.store(false, Ordering::Release); });
            AVCaptureDevice::requestAccessForMediaType_completionHandler(media, &block);
        }
        match status {
            AVAuthorizationStatus::NotDetermined => PERMISSION_NOT_DETERMINED,
            AVAuthorizationStatus::Authorized => PERMISSION_GRANTED,
            AVAuthorizationStatus::Denied => PERMISSION_DENIED,
            AVAuthorizationStatus::Restricted => PERMISSION_RESTRICTED,
            _ => PERMISSION_UNKNOWN,
        }
    }
}

#[cfg(all(feature = "native", target_os = "visionos"))]
pub fn microphone_permission(request: bool) -> u32 {
    use objc2_avf_audio::{AVAudioApplication, AVAudioApplicationRecordPermission};
    unsafe {
        let status = AVAudioApplication::sharedInstance().recordPermission();
        if request && status == AVAudioApplicationRecordPermission::Undetermined
            && PERMISSION_PENDING.compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
            let block = block2::RcBlock::new(|_: objc2::runtime::Bool| { PERMISSION_PENDING.store(false, Ordering::Release); });
            AVAudioApplication::requestRecordPermissionWithCompletionHandler(&block);
        }
        match status {
            AVAudioApplicationRecordPermission::Undetermined => PERMISSION_NOT_DETERMINED,
            AVAudioApplicationRecordPermission::Granted => PERMISSION_GRANTED,
            AVAudioApplicationRecordPermission::Denied => PERMISSION_DENIED,
            _ => PERMISSION_UNKNOWN,
        }
    }
}

#[cfg(all(feature = "native", target_os = "android"))]
pub fn microphone_permission(request: bool) -> u32 {
    use jni::objects::JObject;
    let context = ndk_context::android_context();
    // SAFETY: NativeActivity owns the VM/activity for the lifetime of android_main.
    let Ok(vm) = (unsafe { jni::JavaVM::from_raw(context.vm().cast()) }) else { return PERMISSION_UNKNOWN };
    let Ok(mut env) = vm.attach_current_thread() else { return PERMISSION_UNKNOWN };
    let activity = unsafe { JObject::from_raw(context.context().cast()) };
    if request {
        let _ = env.call_method(&activity, "idtxRequestAudioPermission", "()V", &[]);
    }
    let result = env.call_method(&activity, "idtxAudioPermissionStatus", "()I", &[])
        .ok().and_then(|v| v.i().ok()).map_or(PERMISSION_UNKNOWN, |n| n as u32);
    if env.exception_check().unwrap_or(false) { let _ = env.exception_clear(); }
    result
}

#[cfg(all(feature = "native", target_os = "windows"))]
pub fn microphone_permission(_: bool) -> u32 {
    use windows::Devices::Enumeration::{DeviceAccessInformation, DeviceAccessStatus, DeviceClass};
    match DeviceAccessInformation::CreateFromDeviceClass(DeviceClass::AudioCapture).and_then(|a| a.CurrentStatus()) {
        Ok(DeviceAccessStatus::Allowed) => PERMISSION_GRANTED,
        Ok(DeviceAccessStatus::DeniedByUser) => PERMISSION_DENIED,
        Ok(DeviceAccessStatus::DeniedBySystem) => PERMISSION_RESTRICTED,
        _ => PERMISSION_SYSTEM_CONTROLLED,
    }
}

#[cfg(not(all(feature = "native", any(target_os = "macos", target_os = "visionos", target_os = "android", target_os = "windows"))))]
pub fn microphone_permission(_: bool) -> u32 {
    PERMISSION_UNKNOWN
}

pub fn prepare_session(_input: bool) -> Result<()> {
    #[cfg(all(feature = "native", target_os = "visionos"))]
    unsafe {
        use objc2_avf_audio::{AVAudioSession, AVAudioSessionCategoryPlayAndRecord, AVAudioSessionCategoryPlayback};
        let session = AVAudioSession::sharedInstance();
        let category = if _input { AVAudioSessionCategoryPlayAndRecord } else { AVAudioSessionCategoryPlayback }
            .ok_or(ErrorCode::Unavailable)?;
        session.setCategory_error(category).map_err(|_| ErrorCode::Io)?;
        session.setActive_error(true).map_err(|_| ErrorCode::Io)?;
    }
    Ok(())
}
