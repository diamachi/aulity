import { invoke } from '@tauri-apps/api/core';

export type RouteTarget = 'both' | 'monitor' | 'virtual';
export type RetriggerMode = 'restart' | 'ignore' | 'overlap';
export type ChannelMode = 'mix' | 'left' | 'right';
export type EqFilterType = 'peaking' | 'low_shelf' | 'high_shelf';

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

export interface AudioDeviceDescriptor {
  uid: string;
  name: string;
  transport: string;
  isInput: boolean;
  isOutput: boolean;
  isDefaultInput: boolean;
  isDefaultOutput: boolean;
  sampleRate: number;
}

export interface DeviceProfile {
  deviceUid: string;
  name: string;
  transport: string;
  role: string | null;
  preferredRate: number | null;
  lastSeen: string;
}

export interface MeterInfo {
  running: boolean;
  muted: boolean;
  rms: number;
  peak: number;
}

export interface MicHotkeysInfo {
  muteHotkey: string | null;
  pttHotkey: string | null;
  pttMode: boolean;
}

export interface SavedMicConfig {
  input: string;
  output: string | null;
  gainDb: number;
  hpfHz: number | null;
  noiseSuppressionStrength: number | null;
  gateThresholdDb: number | null;
  gateReleaseMs: number | null;
  channel: ChannelMode | null;
  selfMonitor: boolean | null;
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

export interface EqBand {
  filterType: EqFilterType;
  freqHz: number;
  gainDb: number;
  q: number;
  enabled: boolean;
}

export interface EqProfile {
  name: string;
  preampDb: number;
  autoPreamp: boolean;
  bypass: boolean;
  bands: EqBand[];
}

export interface EqPresetEntry {
  profile: EqProfile;
  builtIn: boolean;
  rawText: string | null;
}

export interface EqCurvePoint {
  freqHz: number;
  db: number;
}

export interface DeviceEqState {
  deviceKey: string;
  profile: EqProfile;
  effectivePreampDb: number;
  curve: EqCurvePoint[];
}

export interface ImportedEqPreview {
  profile: EqProfile;
  rawText: string;
  effectivePreampDb: number;
  curve: EqCurvePoint[];
}

export interface BackupPreview {
  version: number;
  clipsCount: number;
  appPrefsCount: number;
  eqPresetsCount: number;
  deviceEqCount: number;
  deviceProfilesCount: number;
  settingsCount: number;
  skippedDevices: string[];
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
export const audioDeviceDetails = () => invoke<AudioDeviceDescriptor[]>('audio_device_details');
export const listDeviceProfiles = () => invoke<DeviceProfile[]>('list_device_profiles');
export const setDeviceRole = (deviceUid: string, role: string | null) =>
  invoke<void>('set_device_role', { deviceUid, role });

export const startMic = (params: MicStartParams) => invoke<void>('start_mic', { ...params });
export const stopMic = () => invoke<void>('stop_mic');
export const micMeter = () => invoke<MeterInfo>('mic_meter');
export const setMicMuted = (muted: boolean) => invoke<void>('set_mic_muted', { muted });
export const getMicHotkeys = () => invoke<MicHotkeysInfo>('get_mic_hotkeys');
export const setMicHotkeys = (
  muteHotkey: string | null,
  pttHotkey: string | null,
  pttMode: boolean
) => invoke<void>('set_mic_hotkeys', { muteHotkey, pttHotkey, pttMode });
export const getMicSettings = () => invoke<SavedMicConfig | null>('get_mic_settings');
export const startMicTestRecording = () => invoke<void>('start_mic_test_recording');
export const playMicTestRecording = () => invoke<number>('play_mic_test_recording');
export const stopMicTestRecording = () => invoke<void>('stop_mic_test_recording');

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

export const listEqPresets = () => invoke<EqPresetEntry[]>('list_eq_presets');
export const getDeviceEq = (deviceKey: string) =>
  invoke<DeviceEqState>('get_device_eq', { deviceKey });
export const setDeviceEq = (deviceKey: string, profile: EqProfile) =>
  invoke<DeviceEqState>('set_device_eq', { deviceKey, profile });
export const saveEqPreset = (profile: EqProfile, rawText: string | null) =>
  invoke<void>('save_eq_preset', { profile, rawText });
export const deleteEqPreset = (name: string) => invoke<void>('delete_eq_preset', { name });
export const importParametricEqFile = (path: string) =>
  invoke<ImportedEqPreview>('import_parametric_eq_file', { path });
export const previewEqCurve = (profile: EqProfile) =>
  invoke<EqCurvePoint[]>('preview_eq_curve', { profile });

export const openPrivacySettings = (pane: 'audio_capture' | 'microphone') =>
  invoke<void>('open_privacy_settings', { pane });
export const relaunchApp = () => invoke<void>('relaunch_app');
export const exportBackupFile = (path: string) => invoke<void>('export_backup_file', { path });
export const previewBackupFile = (path: string) =>
  invoke<BackupPreview>('preview_backup_file', { path });
export const importBackupFile = (path: string, merge: boolean) =>
  invoke<BackupPreview>('import_backup_file', { path, merge });
export const resetToDefaults = () => invoke<void>('reset_to_defaults');
