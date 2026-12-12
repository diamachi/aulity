<script lang="ts">
  import {
    configureSoundboardRouting,
    playTestTone,
    type DeviceListInfo,
  } from '../lib/ipc';
  import { STRINGS } from '../lib/strings';

  interface Props {
    devices: DeviceListInfo;
    onRefreshDevices: () => Promise<void>;
    onVirtualConfigured: (configured: boolean) => void;
    onStatus: (message: string) => void;
  }

  let { devices, onRefreshDevices, onVirtualConfigured, onStatus }: Props = $props();

  let monitorDevice = $state('');
  let virtualDevice = $state('');
  let monitorGain = $state(1);
  let virtualGain = $state(1);
  let initializedVirtual = $state(false);

  const isMac = typeof navigator !== 'undefined' && navigator.userAgent.includes('Mac');

  $effect(() => {
    if (!initializedVirtual && devices.virtualDevice) {
      virtualDevice = devices.virtualDevice;
      initializedVirtual = true;
    }
  });

  async function applyRouting() {
    try {
      await configureSoundboardRouting({
        monitorDevice: monitorDevice || null,
        virtualDevice: virtualDevice || null,
        monitorGain,
        virtualGain,
      });
      onVirtualConfigured(Boolean(virtualDevice));
      onStatus(
        virtualDevice
          ? `Routing updated (virtual bus: ${virtualDevice}).`
          : 'Routing updated (monitor bus only).'
      );
    } catch (error) {
      onStatus(`Routing update failed: ${error}`);
    }
  }

  async function testTone(route: 'monitor' | 'virtual') {
    try {
      await playTestTone(route);
      onStatus(`Played 440 Hz test tone to ${route} bus.`);
    } catch (error) {
      onStatus(`Test tone failed: ${error}`);
    }
  }
</script>

<section class="routing">
  <h2>{STRINGS.routing.title}</h2>

  <div class="banner" class:ok={Boolean(devices.virtualDevice)}>
    {#if devices.virtualDevice}
      <span>{STRINGS.routing.driverInstalled} <strong>{devices.virtualDevice}</strong></span>
    {:else}
      <span>{isMac ? STRINGS.routing.driverMissingMac : STRINGS.routing.driverMissingWin}</span>
    {/if}
    <button class="secondary" onclick={onRefreshDevices}>{STRINGS.routing.refreshDevices}</button>
  </div>

  <div class="grid">
    <label>
      {STRINGS.routing.monitorDevice}
      <select bind:value={monitorDevice}>
        <option value="">System default ({devices.defaultOutput ?? 'none'})</option>
        {#each devices.outputs as name (name)}
          <option value={name}>{name}</option>
        {/each}
      </select>
    </label>

    <label>
      {STRINGS.routing.virtualDevice}
      <select bind:value={virtualDevice}>
        <option value="">None (disabled)</option>
        {#each devices.outputs as name (name)}
          <option value={name}>{name}</option>
        {/each}
      </select>
    </label>

    <label>
      {STRINGS.routing.monitorGain} · {Math.round(monitorGain * 100)}%
      <input type="range" min="0" max="2" step="0.05" bind:value={monitorGain} />
    </label>

    <label>
      {STRINGS.routing.virtualGain} · {Math.round(virtualGain * 100)}%
      <input type="range" min="0" max="2" step="0.05" bind:value={virtualGain} />
    </label>
  </div>

  <div class="actions">
    <button onclick={applyRouting}>{STRINGS.routing.apply}</button>
    <button class="secondary" onclick={() => testTone('monitor')}>
      {STRINGS.routing.testMonitor}
    </button>
    <button class="secondary" onclick={() => testTone('virtual')} disabled={!virtualDevice}>
      {STRINGS.routing.testVirtual}
    </button>
  </div>
</section>

<style>
  .routing h2 {
    font-size: 1.1rem;
    margin: 0 0 0.75rem;
  }
  .banner {
    display: flex;
    flex-wrap: wrap;
    justify-content: space-between;
    align-items: center;
    gap: 0.75rem;
    padding: 0.75rem;
    margin-bottom: 1rem;
    border-radius: 8px;
    background: #231e19;
    border: 1px solid #594426;
    font-size: 0.82rem;
    color: #f0d7b4;
  }
  .banner.ok {
    background: #17231e;
    border-color: #27533f;
    color: #b7e4ce;
  }
  .grid {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 0.75rem;
  }
  .actions {
    display: flex;
    flex-wrap: wrap;
    gap: 0.5rem;
    margin-top: 1rem;
  }
  label {
    display: flex;
    flex-direction: column;
    gap: 0.25rem;
    font-size: 0.75rem;
    color: #9aa0a6;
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
  button.secondary {
    background: #3a3f44;
  }
</style>
