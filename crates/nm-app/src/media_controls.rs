//! Linux 桌面媒体控制（MPRIS）与媒体键。
//!
//! 通过 `souvlaki` 的 zbus 后端注册 `org.mpris.MediaPlayer2.montis`：
//! `playerctl`、桌面面板与键盘媒体键都能控制播放、看到当前歌曲与进度。
//! 事件回调运行在 MPRIS 线程里，只往队列里塞命令；主线程在 `Tick` 里取出处理。

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use souvlaki::{
    MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition, PlatformConfig,
    SeekDirection,
};

use nm_api::Song;

/// 从 MPRIS 收到的控制命令。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MediaCommand {
    Play,
    Pause,
    Toggle,
    Next,
    Previous,
    Stop,
    SeekBy { forward: bool, duration: Duration },
    SetPosition(Duration),
    SetVolume(f32),
    Raise,
    Quit,
}

/// 发布给桌面环境的播放状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Playback {
    Playing,
    Paused,
    Stopped,
}

pub struct MediaSession {
    controls: Option<MediaControls>,
    events: Arc<Mutex<VecDeque<MediaControlEvent>>>,
    last_metadata: Option<(u64, u64)>,
    last_playback: Option<Playback>,
    last_progress_sync: Instant,
    last_volume: Option<f32>,
}

impl Default for MediaSession {
    fn default() -> Self {
        Self::new()
    }
}

impl MediaSession {
    pub fn new() -> Self {
        let events: Arc<Mutex<VecDeque<MediaControlEvent>>> = Arc::new(Mutex::new(VecDeque::new()));
        let controls = if session_bus_available() {
            let queue = Arc::clone(&events);
            MediaControls::new(PlatformConfig {
                display_name: "Montis",
                dbus_name: "montis",
                hwnd: None,
            })
            .ok()
            .and_then(|mut controls| {
                controls
                    .attach(move |event| {
                        if let Ok(mut queue) = queue.lock() {
                            // 异常忙乱时也别把内存无限堆起来。
                            if queue.len() < 64 {
                                queue.push_back(event.clone());
                            }
                        }
                    })
                    .ok()
                    .map(|_| controls)
            })
        } else {
            None
        };

        Self {
            controls,
            events,
            last_metadata: None,
            last_playback: None,
            last_progress_sync: Instant::now(),
            last_volume: None,
        }
    }

    /// 取出桌面环境发来的命令，由主线程逐条执行。
    pub fn drain_commands(&self) -> Vec<MediaCommand> {
        let events: Vec<MediaControlEvent> = self
            .events
            .lock()
            .map(|mut queue| queue.drain(..).collect())
            .unwrap_or_default();
        events.into_iter().filter_map(command_from_event).collect()
    }

    /// 同步当前歌曲信息；同一首歌不会重复发送。
    pub fn sync_metadata(&mut self, song: Option<&Song>) {
        if self.controls.is_none() {
            return;
        }
        let Some(song) = song else {
            if self.last_metadata.is_some() {
                let failed = self.controls.as_mut().is_some_and(|controls| {
                    controls.set_metadata(MediaMetadata::default()).is_err()
                });
                if failed {
                    self.controls = None;
                } else {
                    self.last_metadata = None;
                }
            }
            return;
        };

        let key = (song.id, song.dt);
        if self.last_metadata == Some(key) {
            return;
        }

        let title = song.name.clone();
        let artist = song.artist_names();
        let album = song.album_name().to_string();
        let cover = song.cover(600);
        let cover_url = (cover.starts_with("http://") || cover.starts_with("https://"))
            .then_some(cover.as_str());
        let duration = (song.dt > 0).then(|| Duration::from_millis(song.dt));
        let metadata = MediaMetadata {
            title: (!title.is_empty()).then_some(title.as_str()),
            album: (!album.is_empty()).then_some(album.as_str()),
            artist: (!artist.is_empty()).then_some(artist.as_str()),
            cover_url,
            duration,
        };

        let failed = self
            .controls
            .as_mut()
            .is_some_and(|controls| controls.set_metadata(metadata).is_err());
        if failed {
            self.controls = None;
        } else {
            self.last_metadata = Some(key);
        }
    }

    /// 同步播放状态与进度（播放中每秒刷新一次，状态变化立即同步）。
    pub fn sync_playback(&mut self, playback: Playback, position: Duration) {
        if self.controls.is_none() {
            return;
        }
        let now = Instant::now();
        let changed = self.last_playback != Some(playback);
        let progress_due = playback == Playback::Playing
            && self.last_progress_sync.elapsed() >= Duration::from_secs(1);
        if !changed && !progress_due {
            return;
        }

        let progress = Some(MediaPosition(position));
        let state = match playback {
            Playback::Playing => MediaPlayback::Playing { progress },
            Playback::Paused => MediaPlayback::Paused { progress },
            Playback::Stopped => MediaPlayback::Stopped,
        };
        let failed = self
            .controls
            .as_mut()
            .is_some_and(|controls| controls.set_playback(state).is_err());
        if failed {
            self.controls = None;
        } else {
            self.last_playback = Some(playback);
            self.last_progress_sync = now;
        }
    }

    /// 同步音量（变化超过 0.5% 才发送，避免每帧刷 D-Bus）。
    pub fn sync_volume(&mut self, volume: f32) {
        if self.controls.is_none() {
            return;
        }
        let volume = volume.clamp(0.0, 1.0);
        if self
            .last_volume
            .is_some_and(|last| (last - volume).abs() < 0.005)
        {
            return;
        }
        let failed = self
            .controls
            .as_mut()
            .is_some_and(|controls| controls.set_volume(f64::from(volume)).is_err());
        if failed {
            self.controls = None;
        } else {
            self.last_volume = Some(volume);
        }
    }
}

fn command_from_event(event: MediaControlEvent) -> Option<MediaCommand> {
    match event {
        MediaControlEvent::Play => Some(MediaCommand::Play),
        MediaControlEvent::Pause => Some(MediaCommand::Pause),
        MediaControlEvent::Toggle => Some(MediaCommand::Toggle),
        MediaControlEvent::Next => Some(MediaCommand::Next),
        MediaControlEvent::Previous => Some(MediaCommand::Previous),
        MediaControlEvent::Stop => Some(MediaCommand::Stop),
        MediaControlEvent::Seek(direction) => Some(MediaCommand::SeekBy {
            forward: matches!(direction, SeekDirection::Forward),
            duration: Duration::from_secs(10),
        }),
        MediaControlEvent::SeekBy(direction, duration) => Some(MediaCommand::SeekBy {
            forward: matches!(direction, SeekDirection::Forward),
            duration,
        }),
        MediaControlEvent::SetPosition(MediaPosition(position)) => {
            Some(MediaCommand::SetPosition(position))
        }
        MediaControlEvent::SetVolume(volume) => Some(MediaCommand::SetVolume(volume as f32)),
        MediaControlEvent::Raise => Some(MediaCommand::Raise),
        MediaControlEvent::Quit => Some(MediaCommand::Quit),
        _ => None,
    }
}

/// 没有会话总线（无桌面环境 / 纯终端）时不必启动 MPRIS 线程。
fn session_bus_available() -> bool {
    if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some() {
        return true;
    }
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(|dir| std::path::PathBuf::from(dir).join("bus").exists())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_media_keys_to_commands() {
        assert_eq!(
            command_from_event(MediaControlEvent::Toggle),
            Some(MediaCommand::Toggle)
        );
        assert_eq!(
            command_from_event(MediaControlEvent::Next),
            Some(MediaCommand::Next)
        );
        assert_eq!(
            command_from_event(MediaControlEvent::Seek(SeekDirection::Forward)),
            Some(MediaCommand::SeekBy {
                forward: true,
                duration: Duration::from_secs(10),
            })
        );
        assert_eq!(
            command_from_event(MediaControlEvent::SeekBy(
                SeekDirection::Backward,
                Duration::from_secs(5)
            )),
            Some(MediaCommand::SeekBy {
                forward: false,
                duration: Duration::from_secs(5),
            })
        );
        assert_eq!(
            command_from_event(MediaControlEvent::SetVolume(0.4)),
            Some(MediaCommand::SetVolume(0.4))
        );
        assert_eq!(
            command_from_event(MediaControlEvent::OpenUri("x".into())),
            None
        );
    }
}
