<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import { listen, type UnlistenFn } from '@tauri-apps/api/event';
  import {
    getMicHotkeys,
    getMicSettings,
    micMeter,
    playMicTestRecording,
    setMicHotkeys,
    setMicMuted,
    startMic,
    startMicTestRecording,
    stopMic,
    stopMicTestRecording,
    type ChannelMode,
    type DeviceListInfo,
  } from '../lib/ipc';
  import { STRINGS } from '../lib/strings';

  const SHARED_BUS_VALUE = '__soundboard_virtual__';

  interface Props {
    devices: DeviceListInfo;
    soundboardVirtualConfigured: boolean;
    active: boolean;
    onStatus: (message: string) => void;
  }

  let { devices, soundboardVirtualConfigured, active, onStatus }: Props = $props();

  let micInput = $state('');
  let micOutput = $state('');
  let channel = $state<ChannelMode>('mix');
  let gainDb = $state(15);
  let hpfHz = $state(80);
  let rnnoisePct = $state(75);
  let gateEnabled = $state(false);
  let gateThresholdDb = $state(-38);
  let gateReleaseMs = $state(120);
  let selfMonitor = $state(false);

  let micRunning = $state(false);
  let micMuted = $state(false);
  let micPeak = $state(0);
  let micRms = $state(0);
  let muteHotkey = $state('');
  let pttHotkey = $state('');
  let pttMode = $state(false);
  let testRecState = $state<'idle' | 'recording' | 'ready' | 'playing'>('idle');
  let meterTimer: ReturnType<typeof setInterval> | null = null;
  let documentHidden = $state(false);
  let unlistenMicState: UnlistenFn | null = null;

  $effect(() => {
    if (!micInput && devices.inputs.length > 0) {
      micInput =
        devices.defaultInput && devices.inputs.includes(devices.defaultInput)
          ? devices.defaultInput
          : devices.inputs[0];
    }
    if (!micOutput) {
      if (soundboardVirtualConfigured) {
        micOutput = SHARED_BUS_VALUE;
      } else if (devices.outputs.length > 0) {
        micOutput =
          devices.virtualDevice ??
          (devices.defaultOutput && devices.outputs.includes(devices.defaultOutput)
            ? devices.defaultOutput
            : devices.outputs[0]);
      }
    }
  });

  $effect(() => {
    const shouldPoll = micRunning && active && !documentHidden;
    if (shouldPoll && !meterTimer) {
      meterTimer = setInterval(async () => {
        try {
          const meter = await micMeter();
          micPeak = meter.peak;
          micRms = meter.rms;
          micMuted = meter.muted;
        } catch {
          // Ignore transient polling errors when mic stops.
        }
      }, 150);
    } else if (!shouldPoll && meterTimer) {
      clearInterval(meterTimer);
      meterTimer = null;
    }
  });

  onMount(() => {
    documentHidden = document.hidden;
    const onVisibility = () => {
      documentHidden = document.hidden;
    };
    document.addEventListener('visibilitychange', onVisibility);

    void (async () => {
      try {
        const saved = await getMicSettings();
        if (saved) {
          micInput = saved.input || micInput;
          micOutput = saved.output ?? SHARED_BUS_VALUE;
          gainDb = saved.gainDb;
          hpfHz = saved.hpfHz ?? 0;
          rnnoisePct = Math.round((saved.noiseSuppressionStrength ?? 0) * 100);
          gateEnabled = saved.gateThresholdDb !== null;
          gateThresholdDb = saved.gateThresholdDb ?? -38;
          gateReleaseMs = saved.gateReleaseMs ?? 120;
          channel = saved.channel ?? 'mix';
          selfMonitor = saved.selfMonitor ?? false;
        }
        const hotkeys = await getMicHotkeys();
        muteHotkey = hotkeys.muteHotkey ?? '';
        pttHotkey = hotkeys.pttHotkey ?? '';
        pttMode = hotkeys.pttMode;
        const meter = await micMeter();
        micRunning = meter.running;
        micMuted = meter.muted;
      } catch {
        // Ignore startup load failures before DB initialization.
      }
      unlistenMicState = await listen<boolean>('mic-state-changed', (event) => {
        micMuted = event.payload;
      });
    })();

    return () => document.removeEventListener('visibilitychange', onVisibility);
  });

  onDestroy(() => {
    if (meterTimer) clearInterval(meterTimer);
    if (unlistenMicState) unlistenMicState();
  });

  async function toggleMute() {
    const next = !micMuted;
    try {
      await setMicMuted(next);
      micMuted = next;
      onStatus(next ? 'Mic muted.' : 'Mic unmuted.');
    } catch (error) {
      onStatus(`Mute toggle failed: ${error}`);
    }
  }

  async function handleSaveHotkeys() {
    try {
      await setMicHotkeys(
        muteHotkey.trim() || null,
        pttHotkey.trim() || null,
        pttMode
      );
      onStatus('Mic hotkeys updated.');
    } catch (error) {
      onStatus(`Mic hotkey failed: ${error}`);
    }
  }

  async function handleStartTestRec() {
    try {
      await startMicTestRecording();
      testRecState = 'recording';
      onStatus('Recording mic test clip (up to 10s)…');
    } catch (error) {
      onStatus(`Test recording failed: ${error}`);
    }
  }

  async function handlePlayTestRec() {
    try {
      const durationSec = await playMicTestRecording();
      testRecState = 'playing';
      onStatus(`Playing ${durationSec.toFixed(1)}s processed mic test.`);
    } catch (error) {
      onStatus(`Test playback failed: ${error}`);
    }
  }

  async function handleStopTestRec() {
    try {
      await stopMicTestRecording();
      testRecState = 'ready';
      onStatus('Stopped test playback.');
    } catch (error) {
      onStatus(`Stop test failed: ${error}`);
    }
  }

  async function handleStart() {
    const sharedMode = micOutput === SHARED_BUS_VALUE;
    try {
      await startMic({
        input: micInput,
        output: sharedMode ? null : micOutput || null,
        gainDb,
        hpfHz: hpfHz === 0 ? null : hpfHz,
        noiseSuppressionStrength: rnnoisePct > 0 ? rnnoisePct / 100 : null,
        gateThresholdDb: gateEnabled ? gateThresholdDb : null,
        gateReleaseMs: gateEnabled ? gateReleaseMs : null,
        channel,
        selfMonitor: sharedMode ? selfMonitor : false,
      });
      micRunning = true;
      onStatus(
        sharedMode
          ? 'Mic running into Soundboard Virtual Bus.'
          : `Mic running into ${micOutput}.`
      );
    } catch (error) {
      onStatus(`Mic failed: ${error}`);
    }
  }

  async function handleStop() {
    try {
      await stopMic();
    } finally {
      micRunning = false;
      micPeak = 0;
      micRms = 0;
      onStatus('Mic stopped.');
    }
  }
</script>

<section class="mic">
  <h2>{STRINGS.mic.title}</h2>
  <div class="mic-grid">
    <label>
      {STRINGS.mic.input}
      <select bind:value={micInput} disabled={micRunning}>
        {#each devices.inputs as name (name)}
          <option value={name}>{name}</option>
        {/each}
      </select>
    </label>

    <label>
      {STRINGS.mic.output}
      <select bind:value={micOutput} disabled={micRunning}>
        {#if soundboardVirtualConfigured}
          <option value={SHARED_BUS_VALUE}>{STRINGS.mic.virtualBusOption}</option>
        {/if}
        {#each devices.outputs as name (name)}
          <option value={name}>{name}</option>
        {/each}
      </select>
    </label>

    <label>
      {STRINGS.mic.channel}
      <select bind:value={channel} disabled={micRunning}>
        <option value="mix">Mix (L+R)</option>
        <option value="left">Left (Ch 1)</option>
        <option value="right">Right (Ch 2)</option>
      </select>
    </label>

    <label>
      {STRINGS.mic.hpf}
      <select bind:value={hpfHz} disabled={micRunning}>
        <option value={0}>Off</option>
        <option value={60}>60 Hz</option>
        <option value={80}>80 Hz</option>
        <option value={100}>100 Hz</option>
        <option value={120}>120 Hz</option>
      </select>
    </label>

    <label>
      {STRINGS.mic.gain} · +{gainDb} dB
      <input type="range" min="0" max="24" step="1" bind:value={gainDb} disabled={micRunning} />
    </label>

    <label>
      {STRINGS.mic.rnnoise} · {rnnoisePct === 0 ? 'Off' : `${rnnoisePct}%`}
      <input
        type="range"
        min="0"
        max="100"
        step="5"
        bind:value={rnnoisePct}
        disabled={micRunning}
      />
    </label>
  </div>

  <div class="gate-box">
    <label class="checkbox">
      <input type="checkbox" bind:checked={gateEnabled} disabled={micRunning} />
      <span>{STRINGS.mic.gateEnabled}</span>
    </label>

    {#if gateEnabled}
      <div class="mic-grid">
        <label>
          {STRINGS.mic.gateThreshold} · {gateThresholdDb} dBFS
          <input
            type="range"
            min="-60"
            max="-10"
            step="1"
            bind:value={gateThresholdDb}
            disabled={micRunning}
          />
        </label>
        <label>
          {STRINGS.mic.gateRelease} · {gateReleaseMs} ms
          <input
            type="range"
            min="20"
            max="500"
            step="10"
            bind:value={gateReleaseMs}
            disabled={micRunning}
          />
        </label>
      </div>
    {/if}
  </div>

  <label class="checkbox">
    <input
      type="checkbox"
      bind:checked={selfMonitor}
      disabled={micRunning || micOutput !== SHARED_BUS_VALUE}
    />
    <span>{STRINGS.mic.selfMonitor}</span>
  </label>

  <div class="row action-row">
    {#if micRunning}
      <button class="panic" onclick={handleStop}>{STRINGS.mic.stop}</button>
      <button class:panic={micMuted} onclick={toggleMute}>
        {micMuted ? STRINGS.mic.unmute : STRINGS.mic.mute}
      </button>
    {:else}
      <button onclick={handleStart} disabled={!micInput || !micOutput}>
        {STRINGS.mic.start}
      </button>
    {/if}
    {#if testRecState === 'recording'}
      <button onclick={handlePlayTestRec}>{STRINGS.mic.testRecPlay}</button>
    {:else if testRecState === 'playing'}
      <button class="secondary" onclick={handleStopTestRec}>{STRINGS.mic.testRecStop}</button>
    {:else}
      <button class="secondary" disabled={!micRunning} onclick={handleStartTestRec}>
        {STRINGS.mic.testRecStart}
      </button>
      {#if testRecState === 'ready'}
        <button class="secondary" onclick={handlePlayTestRec}>{STRINGS.mic.testRecPlay}</button>
      {/if}
    {/if}
  </div>

  <div class="gate-box">
    <div class="mic-grid">
      <label>
        <span>{STRINGS.mic.muteHotkey}</span>
        <input type="text" bind:value={muteHotkey} placeholder="e.g. CmdOrCtrl+Shift+M" />
      </label>
      <label>
        <span>{STRINGS.mic.pttHotkey}</span>
        <input type="text" bind:value={pttHotkey} placeholder="e.g. CmdOrCtrl+Space" />
      </label>
    </div>
    <div class="action-row">
      <label class="checkbox">
        <input type="checkbox" bind:checked={pttMode} />
        <span>{STRINGS.mic.pttMode}</span>
      </label>
      <button class="secondary" onclick={handleSaveHotkeys}>
        {STRINGS.mic.saveHotkeys}
      </button>
    </div>
  </div>

  <div class="meter">
    <div
      class="meter-fill"
      class:clipping={micPeak >= 0.98}
      style={`width: ${Math.min(100, micPeak * 100)}%`}
    ></div>
  </div>
  <p class="status-text">
    Peak {micPeak.toFixed(2)} · RMS {micRms.toFixed(2)}
    {#if micPeak >= 0.98}· LIMITING{/if}
  </p>
</section>

<style>
  .mic h2 {
    font-size: 1.1rem;
    margin: 0 0 0.75rem;
  }
  .mic-grid {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 0.75rem;
  }
  .gate-box {
    margin: 0.9rem 0;
    padding: 0.75rem;
    background: #1e2126;
    border: 1px solid #2c3138;
    border-radius: 8px;
    display: flex;
    flex-direction: column;
    gap: 0.65rem;
  }
  .row {
    margin: 1rem 0;
  }
  .action-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 0.5rem;
  }
  button.secondary {
    background: #2c3138;
  }
  label {
    display: flex;
    flex-direction: column;
    gap: 0.25rem;
    font-size: 0.75rem;
    color: #9aa0a6;
  }
  .checkbox {
    flex-direction: row;
    align-items: center;
    gap: 0.45rem;
    color: #e4e7eb;
    font-size: 0.82rem;
  }
  select,
  input {
    background: #1e2126;
    color: white;
    border: 1px solid #2c3138;
    border-radius: 6px;
    padding: 0.4rem;
  }
  button {
    background: #2d6cdf;
    color: white;
    border: none;
    border-radius: 6px;
    padding: 0.45rem 0.85rem;
    font-size: 0.85rem;
    cursor: pointer;
  }
  button:disabled {
    background: #3a3f44;
    cursor: default;
  }
  button.panic {
    background: #b3261e;
  }
  .meter {
    height: 8px;
    background: #2c3138;
    border-radius: 4px;
    overflow: hidden;
  }
  .meter-fill {
    height: 100%;
    background: #2d6cdf;
    transition: width 0.1s;
  }
  .meter-fill.clipping {
    background: #e53935;
  }
  .status-text {
    margin-top: 0.65rem;
    font-size: 0.82rem;
    color: #9aa0a6;
  }
</style>
