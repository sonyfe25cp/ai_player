//! WASAPI render loopback on the capture worker's COM apartment.
//! This stream never renders audio and never opens another input endpoint.
use super::{
    audio::{Apartment, enumerator, loopback_client},
    microphone::{active_endpoints, endpoint_id, friendly_name, packet},
};
use anyhow::{Context, Result, ensure};
use std::time::{Duration, Instant};
use windows::Win32::Media::Audio::{
    IAudioCaptureClient, IAudioClient, IMMDevice, IMMDeviceEnumerator, eMultimedia, eRender,
};

#[derive(Clone, Default, PartialEq, Eq)]
pub(super) enum Route {
    Off,
    #[default]
    Default,
    Device(String),
}

#[derive(Debug)]
pub(super) struct OutputChanged;

impl std::fmt::Display for OutputChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("默认播放设备已切换，本句已丢弃。")
    }
}

impl std::error::Error for OutputChanged {}

fn default_output(api: &IMMDeviceEnumerator) -> Result<IMMDevice> {
    unsafe { api.GetDefaultAudioEndpoint(eRender, eMultimedia) }.context("未找到默认播放设备")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Output {
    pub id: String,
    pub name: String,
    pub default: bool,
}

pub(super) fn outputs() -> Result<Vec<Output>> {
    let _apartment = Apartment::init()?;
    let api = enumerator()?;
    let default = default_output(&api).and_then(|d| endpoint_id(&d)).ok();
    let mut outputs = Vec::new();
    for (id, device) in active_endpoints(&api, eRender)? {
        let name = friendly_name(&device)
            .ok()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| format!("播放设备 {}", outputs.len() + 1));
        outputs.push(Output {
            default: default.as_ref() == Some(&id),
            id,
            name,
        });
    }
    Ok(outputs)
}

pub(super) struct PlaybackReference {
    // Release the capture service before the client that supplied it.
    input: IAudioCaptureClient,
    client: IAudioClient,
    samples: Vec<i16>,
    follow: Option<(IMMDeviceEnumerator, String)>,
    name: String,
    checked: Instant,
}

impl PlaybackReference {
    pub(super) fn open(selected: Option<&str>) -> Result<Self> {
        let api = enumerator()?;
        let (device, follow) = match selected {
            Some(id) => {
                let (_, device) = active_endpoints(&api, eRender)?
                    .into_iter()
                    .find(|(key, _)| key == id)
                    .context("所选播放设备已断开或被禁用，请刷新并重新选择")?;
                (device, None)
            }
            None => {
                let device = default_output(&api)?;
                let id = endpoint_id(&device)?;
                (device, Some((api, id)))
            }
        };
        let name = friendly_name(&device)
            .ok()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| "播放设备".into());
        let client = loopback_client(&device).context("无法打开播放设备的音频回环")?;
        let input = unsafe { client.GetService() }.context("无法访问系统播放音频")?;
        let size = unsafe { client.GetBufferSize() }.context("无法读取回环缓冲区大小")?;
        ensure!((1..=16_000).contains(&size), "系统播放回环缓冲区大小异常");
        let samples = vec![0; size as usize];
        unsafe { client.Start() }.context("无法启动系统播放回环")?;
        Ok(Self {
            input,
            client,
            samples,
            follow,
            name,
            checked: Instant::now(),
        })
    }

    pub(super) fn name(&self) -> &str {
        &self.name
    }

    /// Forward only available packets as 16 kHz mono PCM and first-frame QPC
    /// in 100 ns units (zero if invalid). An idle renderer may remain empty.
    pub(super) fn drain(&mut self, mut push: impl FnMut(u64, &[i16])) -> Result<()> {
        // A default-route change need not invalidate the old endpoint. Ask
        // the owner to reset its reference history and reopen in that case.
        if let Some((api, id)) = &self.follow
            && self.checked.elapsed() >= Duration::from_secs(1)
        {
            let device = default_output(api)?;
            ensure!(endpoint_id(&device)? == *id, OutputChanged);
            self.checked = Instant::now();
        }
        // A normal 100 ms buffer holds ten 10 ms packets. Never chase new
        // arrivals indefinitely while the microphone also needs servicing.
        for _ in 0..16 {
            let (count, qpc) =
                packet(&self.input, &mut self.samples).context("无法读取系统播放音频")?;
            if count == 0 {
                break;
            }
            // packet() has released WASAPI's buffer before this callback.
            push(qpc, &self.samples[..count]);
        }
        Ok(())
    }
}

impl Drop for PlaybackReference {
    fn drop(&mut self) {
        let _ = unsafe { self.client.Stop() };
    }
}
