import { invoke } from '@tauri-apps/api/core';

export type RouteTarget = 'both' | 'monitor' | 'virtual';
export type RetriggerMode = 'restart' | 'ignore' | 'overlap';
export type ChannelMode = 'mix' | 'left' | 'right';

export interface ClipInfo {
  id: number;
  name: string;
  sourceRate: number;
  sourceChannels: number;
  frames: number;
  seconds: number;
  gain: number;
  looping: boolean;
  retrigger: RetriggerMode;
  route: RouteTarget;
  page: number;
  color: string;
  hotkey: string | null;
  peaks: number[];
}

export interface RestoreResult {
  clips: ClipInfo[];
  skipped: string[];
}

export interface DeviceListInfo {
  inputs: string[];
  outputs: string[];
  defaultInput: string | null;
  defaultOutput: string | null;
  virtualDevice: string | null;
}

export interface MeterInfo {
  running: boolean;
  rms: number;
  peak: number;
}

export interface AudioApp {
  appId: string;
  name: string;
  bundleId: string;
  pids: number[];
  runningOutput: boolean;
  volume: number;
  muted: boolean;
  peak: number;
  ignored: boolean;
  pinned: boolean;
  tapError: string | null;
}

export interface AppMixerSnapshot {
  apps: AudioApp[];
  safeMode: boolean;
}

export interface ClipSettingsParams {
  id: number;
  name: string;
  gain: number;
  looping: boolean;
  retrigger: RetriggerMode;
  route: RouteTarget;
  page: number;
  color: string;
  hotkey: string | null;
}

export interface MicStartParams {
  input: string;
  output: string | null;
  gainDb: number;
  hpfHz: number | null;
  noiseSuppressionStrength: number | null;
  gateThresholdDb: number | null;
  gateReleaseMs: number | null;
  channel: ChannelMode;
  selfMonitor: boolean;
}

export interface SoundboardRoutingParams {
  monitorDevice: string | null;
  virtualDevice: string | null;
  monitorGain: number;
  virtualGain: number;
}

export const SUPPORTED_AUDIO_EXTENSIONS = [
  'wav',
  'mp3',
  'flac',
  'ogg',
  'm4a',
  'aac',
  'alac',
  'aiff',
  'caf',
];

export const importClip = (path: string) => invoke<ClipInfo>('import_clip', { path });
export const restoreClips = () => invoke<RestoreResult>('restore_clips');
export const getSoundboardEnabled = () => invoke<boolean>('get_soundboard_enabled');
export const setSoundboardEnabled = (enabled: boolean) =>
  invoke<RestoreResult>('set_soundboard_enabled', { enabled });
export const playClip = (id: number, route?: RouteTarget) =>
  invoke<void>('play_clip', { id, route: route ?? null });
export const updateClipSettings = (params: ClipSettingsParams) =>
  invoke<void>('update_clip_settings', { ...params });
export const getPanicHotkey = () => invoke<string | null>('get_panic_hotkey');
export const setPanicHotkey = (hotkey: string | null) =>
  invoke<void>('set_panic_hotkey', { hotkey });
export const configureSoundboardRouting = (params: SoundboardRoutingParams) =>
  invoke<void>('configure_soundboard_routing', { ...params });
export const playTestTone = (route: RouteTarget) => invoke<void>('play_test_tone', { route });
export const stopClip = (id: number) => invoke<void>('stop_clip', { id });
export const stopAll = () => invoke<void>('stop_all');
export const removeClip = (id: number) => invoke<void>('remove_clip', { id });

export const audioDevices = () => invoke<DeviceListInfo>('audio_devices');
export const startMic = (params: MicStartParams) => invoke<void>('start_mic', { ...params });
export const stopMic = () => invoke<void>('stop_mic');
export const micMeter = () => invoke<MeterInfo>('mic_meter');

export const listAudioApps = () => invoke<AppMixerSnapshot>('list_audio_apps');
export const setAppVolume = (appId: string, name: string, volume: number) =>
  invoke<void>('set_app_volume', { appId, name, volume });
export const setAppMute = (appId: string, name: string, muted: boolean) =>
  invoke<void>('set_app_mute', { appId, name, muted });
export const setAppIgnored = (appId: string, name: string, ignored: boolean) =>
  invoke<void>('set_app_ignored', { appId, name, ignored });
export const setAppPinned = (appId: string, name: string, pinned: boolean) =>
  invoke<void>('set_app_pinned', { appId, name, pinned });
export const setAppMixerSafeMode = (enabled: boolean) =>
  invoke<void>('set_app_mixer_safe_mode', { enabled });
