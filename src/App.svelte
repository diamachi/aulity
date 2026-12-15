<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import { listen, type UnlistenFn } from '@tauri-apps/api/event';
  import AppMixer from './components/AppMixer.svelte';
  import EqEditor from './components/EqEditor.svelte';
  import MicStudio from './components/MicStudio.svelte';
  import RoutingSetup from './components/RoutingSetup.svelte';
  import SettingsBackup from './components/SettingsBackup.svelte';
  import SoundGrid from './components/SoundGrid.svelte';
  import {
    audioDeviceDetails,
    audioDevices,
    type AudioDeviceDescriptor,
    type DeviceListInfo,
  } from './lib/ipc';
  import { STRINGS } from './lib/strings';

  type Tab = 'soundboard' | 'mic' | 'mixer' | 'eq' | 'routing' | 'settings';

  let activeTab = $state<Tab>('soundboard');
  let status = $state('Ready.');
  let soundboardVirtualConfigured = $state(false);
  let reloadToken = $state(0);
  let deviceDetails = $state<AudioDeviceDescriptor[]>([]);
  let unlistenDevices: UnlistenFn | null = null;

  let devices = $state<DeviceListInfo>({
    inputs: [],
    outputs: [],
    defaultInput: null,
    defaultOutput: null,
    virtualDevice: null,
  });

  async function refreshDevices() {
    try {
      const [list, details] = await Promise.all([audioDevices(), audioDeviceDetails()]);
      devices = list;
      deviceDetails = details;
    } catch (error) {
      status = `Device list failed: ${error}`;
    }
  }

  async function reloadAll() {
    await refreshDevices();
    reloadToken += 1;
  }

  onMount(() => {
    void refreshDevices();
    void (async () => {
      unlistenDevices = await listen('audio-devices-changed', () => {
        void refreshDevices();
      });
    })();
  });

  onDestroy(() => {
    if (unlistenDevices) unlistenDevices();
  });
</script>

<main>
  <header>
    <div>
      <h1>{STRINGS.appName}</h1>
    </div>
    <nav class="tabs" aria-label="Primary">
      <button
        class:active={activeTab === 'soundboard'}
        onclick={() => (activeTab = 'soundboard')}
      >
        {STRINGS.tabs.soundboard}
      </button>
      <button class:active={activeTab === 'mic'} onclick={() => (activeTab = 'mic')}>
        {STRINGS.tabs.mic}
      </button>
      <button class:active={activeTab === 'mixer'} onclick={() => (activeTab = 'mixer')}>
        {STRINGS.tabs.mixer}
      </button>
      <button class:active={activeTab === 'eq'} onclick={() => (activeTab = 'eq')}>
        {STRINGS.tabs.eq}
      </button>
      <button class:active={activeTab === 'routing'} onclick={() => (activeTab = 'routing')}>
        {STRINGS.tabs.routing}
      </button>
      <button class:active={activeTab === 'settings'} onclick={() => (activeTab = 'settings')}>
        {STRINGS.tabs.settings}
      </button>
    </nav>
  </header>

  {#key reloadToken}
    <div class:hidden={activeTab !== 'soundboard'}>
      <SoundGrid onStatus={(msg) => (status = msg)} />
    </div>

    <div class:hidden={activeTab !== 'mic'}>
      <MicStudio
        {devices}
        {soundboardVirtualConfigured}
        active={activeTab === 'mic'}
        onStatus={(msg) => (status = msg)}
      />
    </div>

    <div class:hidden={activeTab !== 'routing'}>
      <RoutingSetup
        {devices}
        onRefreshDevices={refreshDevices}
        onVirtualConfigured={(configured) => (soundboardVirtualConfigured = configured)}
        onStatus={(msg) => (status = msg)}
      />
    </div>

    <div class:hidden={activeTab !== 'mixer'}>
      <AppMixer active={activeTab === 'mixer'} onStatus={(msg) => (status = msg)} />
    </div>

    <div class:hidden={activeTab !== 'eq'}>
      <EqEditor {deviceDetails} onStatus={(msg) => (status = msg)} />
    </div>

    <div class:hidden={activeTab !== 'settings'}>
      <SettingsBackup onReloadAll={reloadAll} onStatus={(msg) => (status = msg)} />
    </div>
  {/key}

  <footer class="status-bar">{status}</footer>
</main>

<style>
  :root {
    color-scheme: dark;
    font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', sans-serif;
    background: #14161a;
    color: #eef1f5;
  }
  main {
    max-width: 820px;
    margin: 1.25rem auto;
    padding: 0 1.25rem 2rem;
  }
  header {
    display: flex;
    flex-wrap: wrap;
    justify-content: space-between;
    align-items: center;
    gap: 0.75rem;
    padding-bottom: 0.9rem;
    margin-bottom: 1rem;
    border-bottom: 1px solid #2c3138;
  }
  h1 {
    font-size: 1.35rem;
    margin: 0;
  }
  .tabs {
    display: flex;
    gap: 0.4rem;
    flex-wrap: wrap;
  }
  .tabs button {
    background: #252930;
    color: #c4c9d0;
    border: none;
    border-radius: 6px;
    padding: 0.45rem 0.85rem;
    font-size: 0.85rem;
    cursor: pointer;
  }
  .tabs button.active {
    background: #2d6cdf;
    color: white;
  }
  .hidden {
    display: none;
  }
  .status-bar {
    margin-top: 1.5rem;
    padding-top: 0.75rem;
    border-top: 1px solid #2c3138;
    font-size: 0.8rem;
    color: #9aa0a6;
  }
</style>
