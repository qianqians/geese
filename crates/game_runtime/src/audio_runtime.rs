//! 运行时音频：rodio 后端初始化、场景音频自动播放、Python 脚本播放/停止命令队列。
//!
//! `AudioSystem`（rodio 的 `OutputStream`）不跨线程，所以 [`AudioRuntime`] 必须在
//! 创建它的线程里更新和销毁。Python 脚本侧通过无锁命令队列（[`enqueue_play`] /
//! [`enqueue_stop`]）提交播放/停止请求，由该线程每帧
//! [`AudioRuntime::process_commands`] 消费：Native 预览路径的逻辑线程现在创建并
//! 更新它。没有可用音频设备（headless / 无声卡）时自动退回静默后端，不会崩。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use audio::{AudioSystem, MixerChannel, Sound, SoundConfig, SourceId};

/// 脚本侧提交的音频命令。
#[derive(Debug, Clone)]
pub enum AudioCommand {
    Play {
        token: u64,
        path: String,
        volume: f32,
        looping: bool,
        channel: String,
    },
    Stop {
        token: u64,
    },
}

static COMMANDS: Mutex<Vec<AudioCommand>> = Mutex::new(Vec::new());
static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

/// Python 脚本入口：把播放请求放进队列，返回 token（可用于 `audio_stop`）。
pub fn enqueue_play(path: &str, volume: f32, looping: bool, channel: &str) -> u64 {
    let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut queue) = COMMANDS.lock() {
        queue.push(AudioCommand::Play {
            token,
            path: path.to_string(),
            volume,
            looping,
            channel: channel.to_string(),
        });
    }
    token
}

/// Python 脚本入口：按 token 停止播放。
pub fn enqueue_stop(token: u64) {
    if let Ok(mut queue) = COMMANDS.lock() {
        queue.push(AudioCommand::Stop { token });
    }
}

/// 取出当前排队的全部音频命令（主线程每帧调用）。
pub fn take_commands() -> Vec<AudioCommand> {
    COMMANDS
        .lock()
        .map(|mut queue| std::mem::take(&mut *queue))
        .unwrap_or_default()
}

/// 测试用：清空尚未消费的命令队列。
pub fn clear_pending_commands() {
    let _ = take_commands();
}

fn parse_channel(name: &str) -> MixerChannel {
    match name.trim().to_ascii_lowercase().as_str() {
        "music" => MixerChannel::Music,
        "voice" => MixerChannel::Voice,
        "ui" => MixerChannel::Ui,
        _ => MixerChannel::Sfx,
    }
}

/// 运行时音频系统：源缓存 + 正在播放的声音表（token → Sound）。
pub struct AudioRuntime {
    system: AudioSystem,
    project_root: PathBuf,
    sources: HashMap<String, SourceId>,
    sounds: HashMap<u64, Arc<dyn Sound>>,
}

impl AudioRuntime {
    /// 尝试创建 rodio 后端；失败（无音频设备等）退回静默后端并告警。
    pub fn new(project_root: &Path) -> Self {
        let system = match AudioSystem::try_with_rodio() {
            Ok(system) => {
                log::info!("[audio] rodio 后端已启用");
                system
            }
            Err(err) => {
                log::warn!("[audio] 音频设备不可用（{err}），使用静默后端");
                AudioSystem::with_null()
            }
        };
        Self::from_system(system, project_root)
    }

    /// 静默后端（测试 / 强制无声）。
    pub fn with_null(project_root: &Path) -> Self {
        Self::from_system(AudioSystem::with_null(), project_root)
    }

    fn from_system(system: AudioSystem, project_root: &Path) -> Self {
        Self {
            system,
            project_root: project_root.to_path_buf(),
            sources: HashMap::new(),
            sounds: HashMap::new(),
        }
    }

    fn resolve_path(&self, path: &str) -> PathBuf {
        let declared = Path::new(path);
        if declared.is_absolute() {
            declared.to_path_buf()
        } else {
            self.project_root.join(declared)
        }
    }

    fn source_for(&mut self, path: &str) -> Result<SourceId, String> {
        if let Some(id) = self.sources.get(path) {
            return Ok(*id);
        }
        let absolute = self.resolve_path(path);
        let bytes = std::fs::read(&absolute)
            .map_err(|err| format!("读取音频 {} 失败：{err}", absolute.display()))?;
        let id = self
            .system
            .load(&bytes)
            .map_err(|err| format!("加载音频 {path} 失败：{err}"))?;
        self.sources.insert(path.to_string(), id);
        Ok(id)
    }

    fn start_play(&mut self, token: u64, path: &str, volume: f32, looping: bool, channel: &str) {
        match self.source_for(path) {
            Ok(id) => {
                let config = SoundConfig {
                    channel: parse_channel(channel),
                    volume,
                    pitch: 1.0,
                    looping,
                    position: None,
                };
                match self.system.play_2d(id, config) {
                    Ok(sound) => {
                        self.sounds.insert(token, sound);
                        log::info!(
                            "[audio] 播放 {path}（token {token}，channel {channel}，looping={looping}）"
                        );
                    }
                    Err(err) => log::error!("[audio] 播放 {path} 失败：{err}"),
                }
            }
            Err(err) => log::error!("[audio] {err}"),
        }
    }

    fn stop_sound(&mut self, token: u64) {
        if let Some(sound) = self.sounds.remove(&token) {
            sound.stop();
            log::info!("[audio] 停止 token {token}");
        }
    }

    /// 按场景清单 `audio` 配置自动播放（`autoplay` 缺省 true）。
    pub fn play_scene_clips(&mut self, clips: &[scene::manifest::AudioClipDef]) {
        for clip in clips {
            if !clip.autoplay.unwrap_or(true) {
                continue;
            }
            let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
            let volume = clip.volume.unwrap_or(1.0);
            let looping = clip.looping.unwrap_or(false);
            let channel = clip.channel.as_deref().unwrap_or("sfx");
            self.start_play(token, &clip.path, volume, looping, channel);
        }
    }

    /// 停止所有正在播放的声音（场景重载时调用）。
    pub fn stop_all(&mut self) {
        for (_, sound) in self.sounds.drain() {
            sound.stop();
        }
    }

    /// 主线程每帧调用：消费脚本排队的播放/停止命令。
    pub fn process_commands(&mut self) {
        for command in take_commands() {
            match command {
                AudioCommand::Play {
                    token,
                    path,
                    volume,
                    looping,
                    channel,
                } => self.start_play(token, &path, volume, looping, &channel),
                AudioCommand::Stop { token } => self.stop_sound(token),
            }
        }
    }

    /// 更新 3D 听者位置（后续 3D 音效使用）。
    pub fn update_listener(&mut self, position: [f32; 3], forward: [f32; 3]) {
        self.system.set_listener(audio::Listener {
            position,
            forward,
            up: [0.0, 1.0, 0.0],
            velocity: [0.0; 3],
        });
    }

    /// 当前仍在追踪的播放实例数。
    pub fn active_sounds(&self) -> usize {
        self.sounds.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-artifacts")
            .join(format!("audio_runtime_{tag}"));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("assets/audio")).unwrap();
        root
    }

    /// 最小合法 WAV（1 个采样，8-bit mono 8000Hz）。
    fn tiny_wav() -> Vec<u8> {
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36u32 + 1).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav.extend_from_slice(&8000u32.to_le_bytes());
        wav.extend_from_slice(&8000u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&8u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&1u32.to_le_bytes());
        wav.push(128);
        wav
    }

    #[test]
    fn scene_clips_autoplay_with_null_backend() {
        clear_pending_commands();
        let root = temp_root("scene");
        std::fs::write(root.join("assets/audio/a.wav"), tiny_wav()).unwrap();
        let mut runtime = AudioRuntime::with_null(&root);
        let clips = vec![
            scene::manifest::AudioClipDef {
                id: "bgm".into(),
                path: "assets/audio/a.wav".into(),
                volume: Some(0.5),
                looping: Some(true),
                autoplay: Some(true),
                channel: Some("music".into()),
            },
            scene::manifest::AudioClipDef {
                id: "muted".into(),
                path: "assets/audio/a.wav".into(),
                volume: None,
                looping: None,
                autoplay: Some(false),
                channel: None,
            },
        ];
        runtime.play_scene_clips(&clips);
        assert_eq!(runtime.active_sounds(), 1, "只有 autoplay 的应播放");
        runtime.stop_all();
        assert_eq!(runtime.active_sounds(), 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn python_command_queue_plays_and_stops() {
        clear_pending_commands();
        let root = temp_root("commands");
        std::fs::write(root.join("assets/audio/a.wav"), tiny_wav()).unwrap();
        let mut runtime = AudioRuntime::with_null(&root);
        let token = enqueue_play("assets/audio/a.wav", 0.8, false, "sfx");
        runtime.process_commands();
        assert_eq!(runtime.active_sounds(), 1);
        enqueue_stop(token);
        runtime.process_commands();
        assert_eq!(runtime.active_sounds(), 0);
        // 不存在的文件只记日志，不 panic
        let _bad = enqueue_play("assets/audio/missing.wav", 1.0, false, "sfx");
        runtime.process_commands();
        assert_eq!(runtime.active_sounds(), 0);
        let _ = std::fs::remove_dir_all(&root);
    }
}
