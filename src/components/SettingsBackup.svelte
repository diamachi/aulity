<script lang="ts">
  import { onMount } from 'svelte';
  import { open, save } from '@tauri-apps/plugin-dialog';
  import {
    exportBackupFile,
    importBackupFile,
    listDeviceProfiles,
    openPrivacySettings,
    previewBackupFile,
    relaunchApp,
    resetToDefaults,
    type BackupPreview,
    type DeviceProfile,
  } from '../lib/ipc';
  import { STRINGS } from '../lib/strings';

  interface Props {
    onReloadAll: () => Promise<void>;
    onStatus: (message: string) => void;
  }

  let { onReloadAll, onStatus }: Props = $props();

  let profiles = $state<DeviceProfile[]>([]);
  let pendingImportPath = $state<string | null>(null);
  let pendingPreview = $state<BackupPreview | null>(null);
  let confirmReset = $state(false);

  async function refreshProfiles() {
    try {
      profiles = await listDeviceProfiles();
    } catch {
      // Ignore if DB not ready.
    }
  }

  onMount(refreshProfiles);

  async function handleExport() {
    const path = await save({
      defaultPath: 'aulity-backup-v1.json',
      filters: [{ name: 'Aulity Backup', extensions: ['json'] }],
    });
    if (typeof path !== 'string') return;
    try {
      await exportBackupFile(path);
      onStatus(`Exported backup to ${path}`);
    } catch (error) {
      onStatus(`Export failed: ${error}`);
    }
  }

  async function handleSelectImport() {
    const selected = await open({
      multiple: false,
      filters: [{ name: 'Aulity Backup', extensions: ['json'] }],
    });
    if (typeof selected !== 'string') return;
    try {
      pendingPreview = await previewBackupFile(selected);
      pendingImportPath = selected;
    } catch (error) {
      onStatus(`Backup preview failed: ${error}`);
    }
  }

  async function applyImport(merge: boolean) {
    if (!pendingImportPath) return;
    try {
      const result = await importBackupFile(pendingImportPath, merge);
      pendingImportPath = null;
      pendingPreview = null;
      await onReloadAll();
      await refreshProfiles();
      onStatus(
        `Imported backup (${result.clipsCount} clips, ${result.deviceEqCount} device EQ profiles).`
      );
    } catch (error) {
      onStatus(`Backup import failed: ${error}`);
    }
  }

  async function handleReset() {
    try {
      await resetToDefaults();
      confirmReset = false;
      await onReloadAll();
      await refreshProfiles();
      onStatus('Reset all settings and library to defaults.');
    } catch (error) {
      onStatus(`Reset failed: ${error}`);
    }
  }
</script>

<section class="settings">
  <h2>{STRINGS.settings.title}</h2>

  <div class="card">
    <h3>{STRINGS.settings.privacyTitle}</h3>
    <div class="row">
      <button class="secondary" onclick={() => openPrivacySettings('audio_capture')}>
        {STRINGS.settings.openAudioCapture}
      </button>
      <button class="secondary" onclick={() => openPrivacySettings('microphone')}>
        {STRINGS.settings.openMicrophone}
      </button>
      <button onclick={() => relaunchApp()}>{STRINGS.settings.relaunch}</button>
    </div>
  </div>

  <div class="card">
    <h3>{STRINGS.settings.backupTitle}</h3>
    <div class="row">
      <button onclick={handleExport}>{STRINGS.settings.exportBtn}</button>
      <button class="secondary" onclick={handleSelectImport}>{STRINGS.settings.importBtn}</button>
    </div>

    {#if pendingPreview}
      <div class="preview">
        <p>
          Backup v{pendingPreview.version}: {pendingPreview.clipsCount} clips ·
          {pendingPreview.appPrefsCount} app mixer rules · {pendingPreview.eqPresetsCount} EQ presets ·
          {pendingPreview.deviceEqCount} matching device EQ profiles
        </p>
        {#if pendingPreview.skippedDevices.length > 0}
          <p class="warn">
            Skipped devices not present on this Mac: {pendingPreview.skippedDevices.join(', ')}
          </p>
        {/if}
        <div class="row">
          <button onclick={() => applyImport(true)}>{STRINGS.settings.mergeBtn}</button>
          <button class="panic" onclick={() => applyImport(false)}>
            {STRINGS.settings.replaceBtn}
          </button>
          <button
            class="secondary"
            onclick={() => {
              pendingImportPath = null;
              pendingPreview = null;
            }}
          >
            {STRINGS.settings.cancelBtn}
          </button>
        </div>
      </div>
    {/if}
  </div>

  <div class="card">
    <h3>{STRINGS.settings.devicesTitle}</h3>
    {#if profiles.length === 0}
      <p class="muted">No devices recorded yet.</p>
    {:else}
      <div class="device-list">
        {#each profiles as dev (dev.deviceUid)}
          <div class="device-row">
            <div>
              <strong>{dev.name}</strong>
              <span class="meta"> · {dev.transport} · {dev.preferredRate ?? '?'} Hz</span>
            </div>
            <span class="uid">{dev.deviceUid}</span>
          </div>
        {/each}
      </div>
    {/if}
  </div>

  <div class="card danger">
    <h3>{STRINGS.settings.resetTitle}</h3>
    {#if !confirmReset}
      <button class="panic" onclick={() => (confirmReset = true)}>
        {STRINGS.settings.resetBtn}
      </button>
    {:else}
      <div class="row">
        <button class="panic" onclick={handleReset}>{STRINGS.settings.resetConfirmBtn}</button>
        <button class="secondary" onclick={() => (confirmReset = false)}>
          {STRINGS.settings.cancelBtn}
        </button>
      </div>
    {/if}
  </div>
</section>

<style>
  h2 {
    font-size: 1.1rem;
    margin: 0 0 0.75rem;
  }
  h3 {
    font-size: 0.9rem;
    margin: 0 0 0.6rem;
  }
  .settings {
    display: flex;
    flex-direction: column;
    gap: 0.85rem;
  }
  .card {
    background: #1e2126;
    border: 1px solid #2c3138;
    border-radius: 10px;
    padding: 0.8rem;
  }
  .card.danger {
    border-color: #5c2825;
  }
  .row {
    display: flex;
    flex-wrap: wrap;
    gap: 0.5rem;
  }
  .preview {
    margin-top: 0.75rem;
    padding-top: 0.65rem;
    border-top: 1px solid #2c3138;
    font-size: 0.8rem;
  }
  .warn {
    color: #f0d7b4;
  }
  .muted,
  .meta,
  .uid {
    color: #9aa0a6;
    font-size: 0.74rem;
  }
  .device-list {
    display: flex;
    flex-direction: column;
    gap: 0.4rem;
  }
  .device-row {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 0.5rem;
    font-size: 0.8rem;
  }
  button {
    background: #2d6cdf;
    color: white;
    border: none;
    border-radius: 6px;
    padding: 0.4rem 0.75rem;
    font-size: 0.8rem;
    cursor: pointer;
  }
  button.secondary {
    background: #3a3f44;
  }
  button.panic {
    background: #b3261e;
  }
</style>
