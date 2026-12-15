<script lang="ts">
  import { onMount } from 'svelte';
  import { open } from '@tauri-apps/plugin-dialog';
  import {
    deleteEqPreset,
    getDeviceEq,
    importParametricEqFile,
    listEqPresets,
    previewEqCurve,
    saveEqPreset,
    setDeviceEq,
    type AudioDeviceDescriptor,
    type EqBand,
    type EqCurvePoint,
    type EqFilterType,
    type EqPresetEntry,
    type EqProfile,
    type ImportedEqPreview,
  } from '../lib/ipc';
  import { STRINGS } from '../lib/strings';

  interface Props {
    deviceDetails: AudioDeviceDescriptor[];
    onStatus: (message: string) => void;
  }

  let { deviceDetails, onStatus }: Props = $props();

  const outputDevices = $derived(deviceDetails.filter((d) => d.isOutput));

  let selectedDeviceKey = $state('');
  let presets = $state<EqPresetEntry[]>([]);
  let selectedPresetName = $state('Flat');
  let presetNameDraft = $state('Custom EQ');
  let viewMode = $state<'graphic' | 'parametric'>('graphic');

  let profile = $state<EqProfile>({
    name: 'Flat',
    preampDb: 0,
    autoPreamp: true,
    bypass: false,
    bands: [],
  });
  let effectivePreampDb = $state(0);
  let curve = $state<EqCurvePoint[]>([]);
  let importPreview = $state<ImportedEqPreview | null>(null);

  const displayedCurve = $derived(importPreview ? importPreview.curve : curve);
  const svgPath = $derived.by(() => {
    if (displayedCurve.length === 0) return '';
    return displayedCurve
      .map((pt, idx) => {
        const x = (idx / Math.max(1, displayedCurve.length - 1)) * 480;
        const clampedDb = Math.max(-18, Math.min(18, pt.db));
        const y = 60 - (clampedDb / 18) * 52;
        return `${idx === 0 ? 'M' : 'L'}${x.toFixed(1)},${y.toFixed(1)}`;
      })
      .join(' ');
  });

  async function refreshPresets() {
    presets = await listEqPresets();
  }

  async function loadDevice(deviceKey: string) {
    if (!deviceKey) return;
    try {
      const state = await getDeviceEq(deviceKey);
      profile = state.profile;
      selectedPresetName = state.profile.name;
      presetNameDraft = state.profile.name;
      effectivePreampDb = state.effectivePreampDb;
      curve = state.curve;
    } catch (error) {
      onStatus(`Failed to load EQ: ${error}`);
    }
  }

  $effect(() => {
    if (outputDevices.length > 0 && !selectedDeviceKey) {
      const def = outputDevices.find((d) => d.isDefaultOutput) ?? outputDevices[0];
      selectedDeviceKey = def.uid;
      loadDevice(def.uid);
    }
  });

  onMount(refreshPresets);

  async function applyProfile(next: EqProfile) {
    if (!selectedDeviceKey) return;
    try {
      const state = await setDeviceEq(selectedDeviceKey, next);
      profile = state.profile;
      effectivePreampDb = state.effectivePreampDb;
      curve = state.curve;
    } catch (error) {
      onStatus(`Failed to apply EQ: ${error}`);
    }
  }

  async function updateBandGain(index: number, gainDb: number) {
    const nextBands = profile.bands.map((b, i) => (i === index ? { ...b, gainDb } : b));
    await applyProfile({ ...profile, bands: nextBands });
  }

  async function updateBandField(index: number, patch: Partial<EqBand>) {
    const nextBands = profile.bands.map((b, i) => (i === index ? { ...b, ...patch } : b));
    await applyProfile({ ...profile, bands: nextBands });
  }

  async function addBand() {
    const nextBands: EqBand[] = [
      ...profile.bands,
      { filterType: 'peaking', freqHz: 1000, gainDb: 0, q: 1.41, enabled: true },
    ];
    await applyProfile({ ...profile, bands: nextBands });
  }

  async function removeBand(index: number) {
    const nextBands = profile.bands.filter((_, i) => i !== index);
    await applyProfile({ ...profile, bands: nextBands });
  }

  async function selectPreset(name: string) {
    const found = presets.find((p) => p.profile.name === name);
    if (!found) return;
    selectedPresetName = name;
    presetNameDraft = name;
    await applyProfile(structuredClone($state.snapshot(found.profile)));
    onStatus(`Applied preset "${name}".`);
  }

  async function handleSavePreset() {
    const trimmed = presetNameDraft.trim();
    if (!trimmed) return;
    try {
      const saved: EqProfile = { ...$state.snapshot(profile), name: trimmed };
      await saveEqPreset(saved, null);
      await refreshPresets();
      selectedPresetName = trimmed;
      profile = saved;
      onStatus(`Saved EQ preset "${trimmed}".`);
    } catch (error) {
      onStatus(`Save preset failed: ${error}`);
    }
  }

  async function handleDeletePreset() {
    const current = presets.find((p) => p.profile.name === selectedPresetName);
    if (!current || current.builtIn) return;
    try {
      await deleteEqPreset(current.profile.name);
      await refreshPresets();
      onStatus(`Deleted preset "${current.profile.name}".`);
    } catch (error) {
      onStatus(`Delete preset failed: ${error}`);
    }
  }

  async function handleImportFile() {
    const selected = await open({
      multiple: false,
      filters: [{ name: 'EqualizerAPO', extensions: ['txt'] }],
    });
    if (typeof selected !== 'string') return;
    try {
      importPreview = await importParametricEqFile(selected);
      onStatus(`Previewing imported EQ "${importPreview.profile.name}".`);
    } catch (error) {
      onStatus(`EQ import failed: ${error}`);
    }
  }

  async function applyImported() {
    if (!importPreview) return;
    try {
      await saveEqPreset(importPreview.profile, importPreview.rawText);
      await refreshPresets();
      await applyProfile(importPreview.profile);
      selectedPresetName = importPreview.profile.name;
      presetNameDraft = importPreview.profile.name;
      importPreview = null;
      onStatus('Applied and saved imported ParametricEQ preset.');
    } catch (error) {
      onStatus(`Apply import failed: ${error}`);
    }
  }

  async function refreshCurveOnly() {
    curve = await previewEqCurve($state.snapshot(profile));
  }
</script>

<section class="eq">
  <div class="header-row">
    <h2>{STRINGS.eq.title}</h2>
    <label class="switch">
      <input
        type="checkbox"
        checked={profile.bypass}
        onchange={(e) =>
          applyProfile({ ...profile, bypass: (e.currentTarget as HTMLInputElement).checked })}
      />
      <span>{STRINGS.eq.bypass}</span>
    </label>
  </div>

  <p class="note">{STRINGS.eq.macosNote}</p>

  <div class="top-grid">
    <label>
      {STRINGS.eq.device}
      <select
        bind:value={selectedDeviceKey}
        onchange={() => loadDevice(selectedDeviceKey)}
      >
        {#each outputDevices as dev (dev.uid)}
          <option value={dev.uid}>
            {dev.name} {dev.isDefaultOutput ? '(Default)' : ''} · {dev.transport}
          </option>
        {/each}
      </select>
    </label>

    <label>
      {STRINGS.eq.preset}
      <select
        value={selectedPresetName}
        onchange={(e) => selectPreset((e.currentTarget as HTMLSelectElement).value)}
      >
        {#each presets as entry (entry.profile.name)}
          <option value={entry.profile.name}>
            {entry.profile.name} {entry.builtIn ? '(Built-in)' : ''}
          </option>
        {/each}
      </select>
    </label>
  </div>

  <div class="toolbar">
    <div class="preset-actions">
      <input type="text" bind:value={presetNameDraft} placeholder="Preset name" />
      <button class="secondary" onclick={handleSavePreset}>{STRINGS.eq.savePreset}</button>
      <button
        class="secondary"
        onclick={handleDeletePreset}
        disabled={presets.find((p) => p.profile.name === selectedPresetName)?.builtIn ?? true}
      >
        {STRINGS.eq.deletePreset}
      </button>
    </div>

    <div class="preset-actions">
      <button class="secondary" onclick={handleImportFile}>{STRINGS.eq.importFile}</button>
      <button
        class:active-mode={viewMode === 'graphic'}
        class="secondary"
        onclick={() => (viewMode = 'graphic')}
      >
        {STRINGS.eq.graphicMode}
      </button>
      <button
        class:active-mode={viewMode === 'parametric'}
        class="secondary"
        onclick={() => (viewMode = 'parametric')}
      >
        {STRINGS.eq.parametricMode}
      </button>
    </div>
  </div>

  {#if importPreview}
    <div class="preview-banner">
      <div>
        <strong>Import preview: {importPreview.profile.name}</strong>
        ({importPreview.profile.bands.length} bands · preamp {importPreview.effectivePreampDb.toFixed(1)} dB)
      </div>
      <div class="preset-actions">
        <button onclick={applyImported}>{STRINGS.eq.applyImport}</button>
        <button class="secondary" onclick={() => (importPreview = null)}>
          {STRINGS.eq.discardImport}
        </button>
      </div>
    </div>
  {/if}

  <div class="curve-box">
    <svg viewBox="0 0 480 120" preserveAspectRatio="none" aria-label="EQ response curve">
      <line x1="0" y1="60" x2="480" y2="60" stroke="#2c3138" stroke-dasharray="4 4" />
      {#if svgPath}
        <path d={svgPath} fill="none" stroke="#4c8df6" stroke-width="2" />
      {/if}
    </svg>
    <div class="preamp-row">
      <label class="switch">
        <input
          type="checkbox"
          checked={profile.autoPreamp}
          onchange={(e) =>
            applyProfile({
              ...profile,
              autoPreamp: (e.currentTarget as HTMLInputElement).checked,
            })}
        />
        <span>{STRINGS.eq.autoPreamp}</span>
      </label>
      <label class="preamp-slider">
        <span>
          {STRINGS.eq.preamp}: {profile.preampDb.toFixed(1)} dB (Effective: {effectivePreampDb.toFixed(1)} dB)
        </span>
        <input
          type="range"
          min="-24"
          max="12"
          step="0.5"
          value={profile.preampDb}
          oninput={(e) => {
            profile.preampDb = Number((e.currentTarget as HTMLInputElement).value);
            refreshCurveOnly();
          }}
          onchange={(e) =>
            applyProfile({
              ...profile,
              preampDb: Number((e.currentTarget as HTMLInputElement).value),
            })}
        />
      </label>
    </div>
  </div>

  {#if viewMode === 'graphic'}
    <div class="graphic-grid">
      {#each profile.bands.slice(0, 10) as band, index (index)}
        <div class="band-col">
          <span class="db-val">{band.gainDb > 0 ? '+' : ''}{band.gainDb.toFixed(1)}</span>
          <input
            class="v-slider"
            type="range"
            min="-18"
            max="18"
            step="0.5"
            value={band.gainDb}
            onchange={(e) =>
              updateBandGain(index, Number((e.currentTarget as HTMLInputElement).value))}
          />
          <span class="freq-label">
            {band.freqHz >= 1000 ? `${(band.freqHz / 1000).toFixed(band.freqHz % 1000 === 0 ? 0 : 1)}k` : band.freqHz}
          </span>
        </div>
      {/each}
    </div>
  {:else}
    <div class="param-list">
      {#each profile.bands as band, index (index)}
        <div class="param-row">
          <input
            type="checkbox"
            checked={band.enabled}
            onchange={(e) =>
              updateBandField(index, { enabled: (e.currentTarget as HTMLInputElement).checked })}
          />
          <select
            value={band.filterType}
            onchange={(e) =>
              updateBandField(index, {
                filterType: (e.currentTarget as HTMLSelectElement).value as EqFilterType,
              })}
          >
            <option value="peaking">PK</option>
            <option value="low_shelf">LS</option>
            <option value="high_shelf">HS</option>
          </select>
          <input
            type="number"
            min="20"
            max="20000"
            value={band.freqHz}
            onchange={(e) =>
              updateBandField(index, { freqHz: Number((e.currentTarget as HTMLInputElement).value) })}
          />
          <input
            type="number"
            min="-18"
            max="18"
            step="0.5"
            value={band.gainDb}
            onchange={(e) =>
              updateBandField(index, { gainDb: Number((e.currentTarget as HTMLInputElement).value) })}
          />
          <input
            type="number"
            min="0.1"
            max="20"
            step="0.1"
            value={band.q}
            onchange={(e) =>
              updateBandField(index, { q: Number((e.currentTarget as HTMLInputElement).value) })}
          />
          <button class="secondary" onclick={() => removeBand(index)}>×</button>
        </div>
      {/each}
      <button class="secondary" onclick={addBand}>{STRINGS.eq.addBand}</button>
    </div>
  {/if}
</section>

<style>
  .header-row,
  .toolbar,
  .preview-banner {
    display: flex;
    flex-wrap: wrap;
    justify-content: space-between;
    align-items: center;
    gap: 0.65rem;
    margin-bottom: 0.75rem;
  }
  h2 {
    font-size: 1.1rem;
    margin: 0;
  }
  .note {
    font-size: 0.78rem;
    color: #9aa0a6;
    margin: 0 0 0.85rem;
  }
  .top-grid {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 0.75rem;
    margin-bottom: 0.75rem;
  }
  .preset-actions {
    display: flex;
    flex-wrap: wrap;
    gap: 0.4rem;
    align-items: center;
  }
  .preview-banner {
    padding: 0.65rem;
    border-radius: 8px;
    background: #17231e;
    border: 1px solid #27533f;
    font-size: 0.8rem;
    color: #b7e4ce;
  }
  .curve-box {
    background: #1a1d22;
    border: 1px solid #2c3138;
    border-radius: 8px;
    padding: 0.65rem;
    margin-bottom: 0.9rem;
  }
  svg {
    width: 100%;
    height: 110px;
    display: block;
  }
  .preamp-row {
    display: flex;
    flex-wrap: wrap;
    justify-content: space-between;
    align-items: center;
    gap: 0.75rem;
    margin-top: 0.5rem;
  }
  .preamp-slider {
    flex: 1;
    min-width: 220px;
  }
  .graphic-grid {
    display: grid;
    grid-template-columns: repeat(10, 1fr);
    gap: 0.4rem;
    background: #1e2126;
    border: 1px solid #2c3138;
    border-radius: 8px;
    padding: 0.75rem 0.5rem;
  }
  .band-col {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 0.4rem;
  }
  .v-slider {
    writing-mode: vertical-lr;
    direction: rtl;
    height: 120px;
    width: 24px;
  }
  .db-val,
  .freq-label {
    font-size: 0.7rem;
    color: #9aa0a6;
  }
  .param-list {
    display: flex;
    flex-direction: column;
    gap: 0.4rem;
  }
  .param-row {
    display: grid;
    grid-template-columns: auto 70px 1fr 1fr 1fr auto;
    gap: 0.4rem;
    align-items: center;
  }
  .switch {
    display: flex;
    flex-direction: row;
    align-items: center;
    gap: 0.4rem;
    font-size: 0.82rem;
    color: #e4e7eb;
  }
  label {
    display: flex;
    flex-direction: column;
    gap: 0.25rem;
    font-size: 0.75rem;
    color: #9aa0a6;
  }
  input,
  select {
    background: #14161a;
    color: white;
    border: 1px solid #2c3138;
    border-radius: 6px;
    padding: 0.35rem 0.45rem;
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
  button.active-mode {
    background: #2d6cdf;
  }
  button:disabled {
    opacity: 0.5;
    cursor: default;
  }
</style>
