<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import {
    listAudioApps,
    openPrivacySettings,
    relaunchApp,
    setAppIgnored,
    setAppMixerSafeMode,
    setAppMute,
    setAppPinned,
    setAppVolume,
    type AudioApp,
  } from '../lib/ipc';
  import { STRINGS } from '../lib/strings';

  interface Props {
    active: boolean;
    onStatus: (message: string) => void;
  }

  let { active, onStatus }: Props = $props();

  const isMac = typeof navigator !== 'undefined' && navigator.userAgent.includes('Mac');
  const maxVolume = isMac ? 4 : 1;

  let apps = $state<AudioApp[]>([]);
  let safeMode = $state(false);
  let showIgnored = $state(false);
  let documentHidden = $state(false);
  let pollTimer: ReturnType<typeof setInterval> | null = null;

  const managedApps = $derived(apps.filter((app) => !app.ignored));
  const ignoredApps = $derived(apps.filter((app) => app.ignored));
  const hasTapError = $derived(!safeMode && apps.some((app) => Boolean(app.tapError)));

  async function refresh() {
    try {
      const snapshot = await listAudioApps();
      apps = snapshot.apps;
      safeMode = snapshot.safeMode;
    } catch (error) {
      onStatus(`App Mixer refresh failed: ${error}`);
    }
  }

  $effect(() => {
    const shouldPoll = active && !documentHidden;
    if (shouldPoll && !pollTimer) {
      refresh();
      pollTimer = setInterval(refresh, 350);
    } else if (!shouldPoll && pollTimer) {
      clearInterval(pollTimer);
      pollTimer = null;
    }
  });

  onMount(() => {
    documentHidden = document.hidden;
    const onVisibility = () => {
      documentHidden = document.hidden;
    };
    document.addEventListener('visibilitychange', onVisibility);
    return () => document.removeEventListener('visibilitychange', onVisibility);
  });

  onDestroy(() => {
    if (pollTimer) clearInterval(pollTimer);
  });

  async function toggleSafeMode() {
    const next = !safeMode;
    try {
      await setAppMixerSafeMode(next);
      safeMode = next;
      onStatus(next ? 'Safe Mode enabled; all app taps released.' : 'Safe Mode disabled.');
      await refresh();
    } catch (error) {
      onStatus(`Safe Mode toggle failed: ${error}`);
    }
  }

  async function handleVolume(app: AudioApp, volume: number) {
    apps = apps.map((item) => (item.appId === app.appId ? { ...item, volume } : item));
    try {
      await setAppVolume(app.appId, app.name, volume);
    } catch (error) {
      onStatus(`Volume update failed: ${error}`);
    }
  }

  async function handleMute(app: AudioApp) {
    const muted = !app.muted;
    apps = apps.map((item) => (item.appId === app.appId ? { ...item, muted } : item));
    try {
      await setAppMute(app.appId, app.name, muted);
    } catch (error) {
      onStatus(`Mute failed: ${error}`);
    }
  }

  async function handlePin(app: AudioApp) {
    const pinned = !app.pinned;
    apps = apps.map((item) => (item.appId === app.appId ? { ...item, pinned } : item));
    try {
      await setAppPinned(app.appId, app.name, pinned);
    } catch (error) {
      onStatus(`Pin failed: ${error}`);
    }
  }

  async function handleIgnore(app: AudioApp, ignored: boolean) {
    apps = apps.map((item) => (item.appId === app.appId ? { ...item, ignored } : item));
    try {
      await setAppIgnored(app.appId, app.name, ignored);
      await refresh();
    } catch (error) {
      onStatus(`Ignore update failed: ${error}`);
    }
  }
</script>

<section class="mixer">
  <div class="header-row">
    <h2>{STRINGS.mixer.title}</h2>
    <label class="safe-toggle">
      <input type="checkbox" checked={safeMode} onchange={toggleSafeMode} />
      <span>{STRINGS.mixer.safeMode}</span>
    </label>
  </div>

  {#if hasTapError}
    <div class="warning">
      <p>{STRINGS.mixer.permissionHint}</p>
      {#if isMac}
        <div class="warning-actions">
          <button class="secondary" onclick={() => openPrivacySettings('audio_capture')}>
            {STRINGS.mixer.openSettings}
          </button>
          <button onclick={() => relaunchApp()}>{STRINGS.mixer.relaunch}</button>
        </div>
      {/if}
    </div>
  {/if}

  {#if managedApps.length === 0}
    <p class="empty">{STRINGS.mixer.empty}</p>
  {:else}
    <div class="list">
      {#each managedApps as app (app.appId)}
        <article class="app-row">
          <div class="app-meta">
            <div>
              <h3>{app.name}</h3>
              <p class="sub">
                {app.bundleId || app.appId} ·
                {app.runningOutput ? 'Active' : 'Pinned (silent)'}
                {#if app.tapError}· Tap unavailable{/if}
              </p>
            </div>
            <div class="row-actions">
              <button class:muted={app.muted} onclick={() => handleMute(app)}>
                {app.muted ? STRINGS.mixer.unmute : STRINGS.mixer.mute}
              </button>
              <button class="secondary" onclick={() => handlePin(app)}>
                {app.pinned ? STRINGS.mixer.unpin : STRINGS.mixer.pin}
              </button>
              <button class="secondary" onclick={() => handleIgnore(app, true)}>
                {STRINGS.mixer.ignore}
              </button>
            </div>
          </div>

          <div class="fader-row">
            <input
              type="range"
              min="0"
              max={maxVolume}
              step="0.05"
              value={app.volume}
              oninput={(e) => handleVolume(app, Number((e.currentTarget as HTMLInputElement).value))}
              disabled={safeMode}
            />
            <span class="pct">{Math.round(app.volume * 100)}%</span>
            {#if isMac}
              <div class="presets">
                {#each [1, 2, 3, 4] as boost (boost)}
                  <button
                    class="preset"
                    class:active-preset={Math.abs(app.volume - boost) < 0.05}
                    onclick={() => handleVolume(app, boost)}
                    disabled={safeMode}
                  >
                    {boost}x
                  </button>
                {/each}
              </div>
            {/if}
          </div>

          <div class="meter">
            <div class="meter-fill" style={`width: ${Math.min(100, app.peak * 100)}%`}></div>
          </div>
        </article>
      {/each}
    </div>
  {/if}

  {#if ignoredApps.length > 0}
    <div class="ignored">
      <button class="secondary" onclick={() => (showIgnored = !showIgnored)}>
        {STRINGS.mixer.ignoredTitle} ({ignoredApps.length})
      </button>
      {#if showIgnored}
        <div class="ignored-list">
          {#each ignoredApps as app (app.appId)}
            <div class="ignored-row">
              <span>{app.name} ({app.bundleId || app.appId})</span>
              <button class="secondary" onclick={() => handleIgnore(app, false)}>
                {STRINGS.mixer.restore}
              </button>
            </div>
          {/each}
        </div>
      {/if}
    </div>
  {/if}
</section>

<style>
  .header-row {
    display: flex;
    flex-wrap: wrap;
    justify-content: space-between;
    align-items: center;
    gap: 0.75rem;
    margin-bottom: 0.9rem;
  }
  h2 {
    font-size: 1.1rem;
    margin: 0;
  }
  .safe-toggle {
    display: flex;
    align-items: center;
    gap: 0.45rem;
    font-size: 0.82rem;
    color: #f4c7c3;
  }
  .warning {
    background: #2b1d1c;
    border: 1px solid #6b2e2a;
    border-radius: 8px;
    padding: 0.65rem 0.75rem;
    font-size: 0.8rem;
    color: #f4c7c3;
    margin-bottom: 0.9rem;
    display: flex;
    flex-direction: column;
    gap: 0.5rem;
  }
  .warning p {
    margin: 0;
  }
  .warning-actions {
    display: flex;
    flex-wrap: wrap;
    gap: 0.5rem;
  }
  .list {
    display: flex;
    flex-direction: column;
    gap: 0.65rem;
  }
  .app-row {
    background: #1e2126;
    border: 1px solid #2c3138;
    border-radius: 10px;
    padding: 0.75rem;
    display: flex;
    flex-direction: column;
    gap: 0.55rem;
  }
  .app-meta {
    display: flex;
    flex-wrap: wrap;
    justify-content: space-between;
    align-items: center;
    gap: 0.5rem;
  }
  .app-meta h3 {
    font-size: 0.9rem;
    margin: 0;
  }
  .sub {
    margin: 0.15rem 0 0;
    font-size: 0.72rem;
    color: #9aa0a6;
  }
  .row-actions {
    display: flex;
    gap: 0.35rem;
  }
  .fader-row {
    display: flex;
    align-items: center;
    gap: 0.65rem;
    flex-wrap: wrap;
  }
  .fader-row input[type='range'] {
    flex: 1;
    min-width: 140px;
  }
  .pct {
    width: 44px;
    text-align: right;
    font-size: 0.8rem;
    color: #cfd5dc;
  }
  .presets {
    display: flex;
    gap: 0.25rem;
  }
  .preset {
    background: #252930;
    padding: 0.25rem 0.45rem;
    font-size: 0.72rem;
  }
  .preset.active-preset {
    background: #2d6cdf;
  }
  .meter {
    height: 6px;
    background: #2c3138;
    border-radius: 3px;
    overflow: hidden;
  }
  .meter-fill {
    height: 100%;
    background: #2d6cdf;
    transition: width 0.1s;
  }
  .ignored {
    margin-top: 1rem;
  }
  .ignored-list {
    margin-top: 0.5rem;
    display: flex;
    flex-direction: column;
    gap: 0.4rem;
  }
  .ignored-row {
    display: flex;
    justify-content: space-between;
    align-items: center;
    background: #1a1d22;
    border: 1px solid #2c3138;
    border-radius: 6px;
    padding: 0.45rem 0.65rem;
    font-size: 0.78rem;
    color: #9aa0a6;
  }
  .empty {
    color: #9aa0a6;
  }
  button {
    background: #2d6cdf;
    color: white;
    border: none;
    border-radius: 6px;
    padding: 0.35rem 0.65rem;
    font-size: 0.78rem;
    cursor: pointer;
  }
  button.secondary {
    background: #3a3f44;
  }
  button.muted {
    background: #b3261e;
  }
  button:disabled {
    background: #3a3f44;
    cursor: default;
  }
</style>
