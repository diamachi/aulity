<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import {
    micMeter,
    startMic,
    stopMic,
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
  let micPeak = $state(0);
  let micRms = $state(0);
  let meterTimer: ReturnType<typeof setInterval> | null = null;
  let documentHidden = $state(false);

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
    return () => document.removeEventListener('visibilitychange', onVisibility);
  });

  onDestroy(() => {
    if (meterTimer) clearInterval(meterTimer);
  });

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

  <div class="row">
    {#if micRunning}
      <button class="panic" onclick={handleStop}>{STRINGS.mic.stop}</button>
    {:else}
      <button onclick={handleStart} disabled={!micInput || !micOutput}>
        {STRINGS.mic.start}
      </button>
    {/if}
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
