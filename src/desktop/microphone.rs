//! WASAPI input. COM interfaces and stream buffers never leave the caller's worker thread.
use super::audio::{Apartment, Running, enumerator, pcm_client};
use super::{
    echo::Echo,
    playback_reference::{PlaybackReference, Route},
};
use anyhow::{Context, Result, anyhow, ensure};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Devices::FunctionDiscovery::PKEY_Device_FriendlyName,
        Foundation::E_ACCESSDENIED,
        Media::Audio::{
            AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR,
            AUDCLNT_E_DEVICE_IN_USE, AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_E_RESOURCES_INVALIDATED,
            AUDCLNT_E_SERVICE_NOT_RUNNING, AUDCLNT_E_UNSUPPORTED_FORMAT, DEVICE_STATE_ACTIVE,
            EDataFlow, Endpoints::IAudioEndpointVolume, IAudioCaptureClient, IMMDevice,
            IMMDeviceEnumerator, eCapture, eConsole,
        },
        System::Com::{CLSCTX_ALL, CoTaskMemFree, STGM_READ},
    },
    core::{BSTR, Error},
};

#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub default: bool,
    pub muted: Option<bool>,
    /// Endpoint volume, from 0.0 to 1.0. Not a signal level.
    pub volume: Option<f32>,
}

pub(super) fn endpoint_id(device: &IMMDevice) -> Result<String> {
    let id = unsafe { device.GetId() }.context("无法读取音频设备标识")?;
    ensure!(!id.is_null(), "音频设备标识为空");
    // IMMDevice::GetId returns a null-terminated string owned by the caller.
    let text = unsafe { id.to_string() };
    unsafe { CoTaskMemFree(Some(id.as_ptr().cast())) };
    text.context("音频设备标识格式无效")
}

pub(super) fn active_endpoints(
    api: &IMMDeviceEnumerator,
    flow: EDataFlow,
) -> Result<Vec<(String, IMMDevice)>> {
    let endpoints = unsafe { api.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) }
        .context("无法枚举可用的音频设备")?;
    let count = unsafe { endpoints.GetCount() }.context("无法读取音频设备数量")?;
    let mut active = Vec::new();
    for index in 0..count {
        // USB devices can disappear after the enumeration snapshot.
        if let Ok(device) = unsafe { endpoints.Item(index) }
            && let Ok(id) = endpoint_id(&device)
        {
            active.push((id, device));
        }
    }
    Ok(active)
}

pub(super) fn friendly_name(device: &IMMDevice) -> windows::core::Result<String> {
    let store = unsafe { device.OpenPropertyStore(STGM_READ)? };
    let name = unsafe { store.GetValue(&PKEY_Device_FriendlyName)? };
    Ok(BSTR::try_from(&name)?.to_string())
}

fn levels(endpoint: Option<&IAudioEndpointVolume>) -> (Option<bool>, Option<f32>) {
    let Some(endpoint) = endpoint else {
        return (None, None);
    };
    let mute = unsafe { endpoint.GetMute() }.ok().map(|v| v.as_bool());
    let volume = unsafe { endpoint.GetMasterVolumeLevelScalar() }.ok();
    (mute, volume)
}

pub fn devices() -> Result<Vec<Device>> {
    let _apartment = Apartment::init()?;
    let api = enumerator()?;
    let default = unsafe { api.GetDefaultAudioEndpoint(eCapture, eConsole) }
        .ok()
        .and_then(|d| endpoint_id(&d).ok());
    let mut devices = Vec::new();
    for (id, device) in active_endpoints(&api, eCapture)? {
        let endpoint = unsafe { device.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) }.ok();
        let (muted, volume) = levels(endpoint.as_ref());
        let name = friendly_name(&device)
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("录音设备 {}", devices.len() + 1));
        devices.push(Device {
            default: default.as_ref() == Some(&id),
            id,
            name,
            muted,
            volume,
        });
    }
    Ok(devices)
}

fn select_input(id: Option<&str>) -> Result<IMMDevice> {
    let api = enumerator()?;
    match id {
        Some(id) => active_endpoints(&api, eCapture)?
            .into_iter()
            .find_map(|(key, device)| (id == key).then_some(device))
            .context("所选麦克风已断开或被禁用，请刷新并重新选择"),
        None => unsafe { api.GetDefaultAudioEndpoint(eCapture, eConsole) }
            .context("未找到默认麦克风，请在 Windows 声音设置中选择输入设备"),
    }
}

fn check_levels(endpoint: Option<&IAudioEndpointVolume>) -> Result<()> {
    let (muted, volume) = levels(endpoint);
    ensure!(
        muted != Some(true),
        "麦克风已静音，请在设备或 Windows 声音设置中解除静音"
    );
    ensure!(
        volume != Some(0.0),
        "麦克风输入音量为零，请在 Windows 声音设置中调高音量"
    );
    Ok(())
}

fn audio_error(error: Error) -> anyhow::Error {
    let message = match error.code() {
        E_ACCESSDENIED => "Windows 拒绝访问麦克风，请允许桌面应用使用麦克风",
        AUDCLNT_E_DEVICE_INVALIDATED | AUDCLNT_E_RESOURCES_INVALIDATED => {
            "麦克风已断开或配置发生变化，请刷新并重新选择"
        }
        AUDCLNT_E_DEVICE_IN_USE => "麦克风正被其他应用独占，请关闭该应用后重试",
        AUDCLNT_E_SERVICE_NOT_RUNNING => "Windows 音频服务未运行",
        AUDCLNT_E_UNSUPPORTED_FORMAT => "麦克风不支持转换为 16 kHz 单声道，请检查设备驱动",
        _ => "麦克风采集失败，请检查输入设备和 Windows 麦克风权限",
    };
    anyhow!("{message}（0x{:08X}）", error.code().0 as u32)
}

pub(super) fn packet(input: &IAudioCaptureClient, samples: &mut [i16]) -> Result<(usize, u64)> {
    let mut data = std::ptr::null_mut();
    let mut frames = 0;
    let mut flags = 0;
    let mut qpc = 0;
    unsafe { input.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc)) }
        .map_err(audio_error)?;
    if frames == 0 {
        return Ok((0, 0));
    }
    // GetBuffer guarantees a complete packet until ReleaseBuffer. Copy bytes
    // without assuming alignment and release before running external callbacks.
    let count = frames as usize;
    let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
    let valid = count <= samples.len() && (silent || !data.is_null());
    if valid {
        if silent {
            samples[..count].fill(0);
        } else {
            unsafe { std::ptr::copy_nonoverlapping(data, samples.as_mut_ptr().cast(), count * 2) };
        }
    }
    unsafe { input.ReleaseBuffer(frames) }.map_err(audio_error)?;
    ensure!(valid, "音频设备返回了无效的音频包");
    if flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 != 0 {
        qpc = 0;
    }
    Ok((count, qpc))
}

/// Deliver mono 16 kHz PCM. The sole empty slice signals that Start succeeded.
pub(super) fn capture(
    id: Option<&str>,
    cancel: &AtomicBool,
    limit: Duration,
    route: &Route,
    mut on_reference: impl FnMut(&str, bool),
    mut on_samples: impl FnMut(&[i16]) -> bool,
) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Ok(());
    }
    let _apartment = Apartment::init()?;
    let device = select_input(id)?;
    let endpoint = unsafe { device.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) }.ok();
    check_levels(endpoint.as_ref())?;
    let client = pcm_client(&device, 16_000).map_err(audio_error)?;
    let input: IAudioCaptureClient = unsafe { client.GetService() }.map_err(audio_error)?;
    let size = unsafe { client.GetBufferSize() }.map_err(audio_error)?;
    ensure!((1..=80_000).contains(&size), "麦克风返回了无效的缓冲区大小");
    let mut samples = vec![0i16; size as usize];
    if cancel.load(Ordering::Relaxed) {
        return Ok(());
    }
    // Never open the render endpoint for metering or voiceprint enrollment.
    // The two streams live and die together, including on cancellation.
    let reference = match route {
        Route::Off => None,
        Route::Default => Some(PlaybackReference::open(None)),
        Route::Device(id) => Some(PlaybackReference::open(Some(id))),
    };
    const HELP: &str =
        "请在「设置 → 语音输入」选择可用的播放设备，或关闭「过滤电脑播放声」后重试。";
    let mut reference = reference.transpose().map_err(|e| anyhow!("{e}。{HELP}"))?;
    let mut echo = reference.as_ref().map(|r| {
        on_reference(r.name(), false);
        Echo::new()
    });
    let mut audible = false;
    let started = Instant::now();
    unsafe { client.Start() }.map_err(audio_error)?;
    let _running = Running(&client);
    if cancel.load(Ordering::Relaxed) || !on_samples(&[]) {
        return Ok(());
    }
    let mut last_packet = Instant::now();
    let mut last_check = last_packet;
    while !cancel.load(Ordering::Relaxed) && started.elapsed() < limit {
        if last_check.elapsed() >= Duration::from_millis(500) {
            check_levels(endpoint.as_ref())?;
            last_check = Instant::now();
        }
        let (count, qpc) = packet(&input, &mut samples)?;
        if count == 0 {
            ensure!(
                last_packet.elapsed() < Duration::from_secs(3),
                "麦克风连续 3 秒没有返回音频数据，请检查连接和麦克风权限"
            );
            thread::sleep(Duration::from_millis(5));
            continue;
        }
        last_packet = Instant::now();
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let pcm = &samples[..count];
        if let (Some(reference), Some(echo)) = (&mut reference, &mut echo) {
            reference
                .drain(|time, playback| echo.render(time, playback))
                .map_err(|e| {
                    if e.is::<super::playback_reference::OutputChanged>() {
                        e
                    } else {
                        anyhow!("{e}。{HELP}")
                    }
                })?;
            if !echo.capture(qpc, pcm, &mut on_samples)? {
                break;
            }
            if echo.has_signal() != audible {
                audible = echo.has_signal();
                on_reference(reference.name(), audible);
            }
        } else if !on_samples(pcm) {
            break;
        }
    }
    Ok(())
}
