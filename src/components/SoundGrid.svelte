<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import { getCurrentWebview } from '@tauri-apps/api/webview';
  import { open } from '@tauri-apps/plugin-dialog';
  import {
    SUPPORTED_AUDIO_EXTENSIONS,
    getPanicHotkey,
    getSoundboardEnabled,
    importClip,
    playClip,
    removeClip,
    restoreClips,
    setPanicHotkey,
    setSoundboardEnabled,
    stopAll,
    stopClip,
    updateClipSettings,
    type ClipInfo,
    type RetriggerMode,
    type RouteTarget,
  } from '../lib/ipc';
  import { STRINGS } from '../lib/strings';

  interface Props {
    onStatus: (message: string) => void;
  }

  let { onStatus }: Props = $props();

  let enabled = $state(true);
  let clips = $state<ClipInfo[]>([]);
  let busy = $state(false);
  let dragging = $state(false);
  let search = $state('');
  let activePage = $state<number | 'all'>('all');
  let panicHotkey = $state('');

  let editingId = $state<number | null>(null);
  let draftName = $state('');
  let draftGain = $state(1);
  let draftLooping = $state(false);
  let draftRetrigger = $state<RetriggerMode>('restart');
  let draftRoute = $state<RouteTarget>('both');
  let draftPage = $state(0);
  let draftColor = $state('#2d6cdf');
  let draftHotkey = $state('');

  let unlistenDrop: (() => void) | null = null;

  const pages = $derived.by(() => {
    const set = new Set<number>(clips.map((c) => c.page));
    return Array.from(set).sort((a, b) => a - b);
  });

  const visibleClips = $derived.by(() => {
    const query = search.trim().toLowerCase();
    return clips.filter((clip) => {
      if (activePage !== 'all' && clip.page !== activePage) return false;
      if (query && !clip.name.toLowerCase().includes(query)) return false;
      return true;
    });
  });

  onMount(async () => {
    try {
      enabled = await getSoundboardEnabled();
      panicHotkey = (await getPanicHotkey()) ?? '';
      if (enabled) {
        const result = await restoreClips();
        clips = result.clips;
        if (result.skipped.length > 0) {
          onStatus(`Skipped missing files: ${result.skipped.join(', ')}`);
        } else if (clips.length > 0) {
          onStatus(`Restored ${clips.length} clip(s).`);
        }
      }
    } catch (error) {
      onStatus(`Restore failed: ${error}`);
    }

    try {
      unlistenDrop = await getCurrentWebview().onDragDropEvent(async (event) => {
        if (event.payload.type === 'enter' || event.payload.type === 'over') {
          dragging = true;
        } else if (event.payload.type === 'leave') {
          dragging = false;
        } else if (event.payload.type === 'drop') {
          dragging = false;
          if (enabled) {
            await importPaths(event.payload.paths);
          }
        }
      });
    } catch {
      // Browser preview without Tauri webview simply omits native drag-drop.
    }
  });

  onDestroy(() => {
    unlistenDrop?.();
  });

  async function toggleEnabled() {
    const next = !enabled;
    try {
      const result = await setSoundboardEnabled(next);
      enabled = next;
      clips = result.clips;
      editingId = null;
      onStatus(next ? 'Soundboard enabled.' : 'Soundboard disabled.');
    } catch (error) {
      onStatus(`Toggle failed: ${error}`);
    }
  }

  async function savePanic() {
    try {
      const normalized = panicHotkey.trim() || null;
      await setPanicHotkey(normalized);
      panicHotkey = normalized ?? '';
      onStatus(normalized ? `Panic hotkey set to ${normalized}` : 'Panic hotkey cleared.');
    } catch (error) {
      onStatus(`Invalid panic hotkey: ${error}`);
    }
  }

  async function importPaths(paths: string[]) {
    const audioPaths = paths.filter((path) => {
      const ext = path.split('.').pop()?.toLowerCase() ?? '';
      return SUPPORTED_AUDIO_EXTENSIONS.includes(ext);
    });
    if (audioPaths.length === 0) return;

    busy = true;
    for (const path of audioPaths) {
      try {
        const info = await importClip(path);
        clips.push(info);
        onStatus(`Imported ${info.name}`);
      } catch (error) {
        onStatus(`Import failed: ${error}`);
      }
    }
    busy = false;
  }

  async function chooseFiles() {
    const selected = await open({
      multiple: true,
      filters: [{ name: 'Audio', extensions: SUPPORTED_AUDIO_EXTENSIONS }],
    });
    if (!Array.isArray(selected) || selected.length === 0) return;
    await importPaths(selected);
  }

  function startEdit(clip: ClipInfo) {
    if (editingId === clip.id) {
      editingId = null;
      return;
    }
    editingId = clip.id;
    draftName = clip.name;
    draftGain = clip.gain;
    draftLooping = clip.looping;
    draftRetrigger = clip.retrigger;
    draftRoute = clip.route;
    draftPage = clip.page;
    draftColor = clip.color;
    draftHotkey = clip.hotkey ?? '';
  }

  async function saveEdit(id: number) {
    try {
      const hotkey = draftHotkey.trim() || null;
      await updateClipSettings({
        id,
        name: draftName.trim() || 'Clip',
        gain: draftGain,
        looping: draftLooping,
        retrigger: draftRetrigger,
        route: draftRoute,
        page: Math.max(0, Math.floor(draftPage)),
        color: draftColor,
        hotkey,
      });
      clips = clips.map((clip) =>
        clip.id === id
          ? {
              ...clip,
              name: draftName.trim() || 'Clip',
              gain: draftGain,
              looping: draftLooping,
              retrigger: draftRetrigger,
              route: draftRoute,
              page: Math.max(0, Math.floor(draftPage)),
              color: draftColor,
              hotkey,
            }
          : clip
      );
      editingId = null;
      onStatus('Clip settings saved.');
    } catch (error) {
      onStatus(`Save failed: ${error}`);
    }
  }

  async function handlePlay(id: number) {
    try {
      await playClip(id);
    } catch (error) {
      onStatus(`Playback failed: ${error}`);
    }
  }

  async function handleStop(id: number) {
    try {
      await stopClip(id);
    } catch (error) {
      onStatus(`Stop failed: ${error}`);
    }
  }

  async function handleRemove(id: number) {
    try {
      await removeClip(id);
      clips = clips.filter((clip) => clip.id !== id);
      if (editingId === id) editingId = null;
    } catch (error) {
      onStatus(`Remove failed: ${error}`);
    }
  }

  async function handleStopAll() {
    try {
      await stopAll();
      onStatus('Stopped all clips.');
    } catch (error) {
      onStatus(`Stop all failed: ${error}`);
    }
  }
</script>

<section class:drop-active={dragging}>
  <div class="toolbar">
    <label class="switch">
      <input type="checkbox" checked={enabled} onchange={toggleEnabled} />
      <span>{STRINGS.soundboard.masterLabel}</span>
    </label>

    <div class="panic-group">
      <input
        class="hotkey-input"
        type="text"
        placeholder={STRINGS.soundboard.panicHotkeyPlaceholder}
        bind:value={panicHotkey}
        disabled={!enabled}
      />
      <button class="secondary" onclick={savePanic} disabled={!enabled}>
        {STRINGS.soundboard.saveHotkey}
      </button>
      <button class="panic" onclick={handleStopAll} disabled={!enabled || clips.length === 0}>
        {STRINGS.soundboard.stopAll}
      </button>
    </div>
  </div>

  {#if !enabled}
    <p class="empty">{STRINGS.soundboard.disabledBanner}</p>
  {:else}
    <div class="controls">
      <div class="import-row">
        <button onclick={chooseFiles} disabled={busy}>{STRINGS.soundboard.importButton}</button>
        <span class="hint">{STRINGS.soundboard.dropHint}</span>
      </div>
      <input
        class="search"
        type="search"
        placeholder={STRINGS.soundboard.searchPlaceholder}
        bind:value={search}
      />
    </div>

    {#if pages.length > 1}
      <div class="pages">
        <button
          class:active-page={activePage === 'all'}
          class="page-tab"
          onclick={() => (activePage = 'all')}
        >
          {STRINGS.soundboard.allPages}
        </button>
        {#each pages as page (page)}
          <button
            class:active-page={activePage === page}
            class="page-tab"
            onclick={() => (activePage = page)}
          >
            {STRINGS.soundboard.pagePrefix} {page + 1}
          </button>
        {/each}
      </div>
    {/if}

    {#if clips.length === 0}
      <p class="empty">{STRINGS.soundboard.empty}</p>
    {:else if visibleClips.length === 0}
      <p class="empty">{STRINGS.soundboard.noMatches}</p>
    {:else}
      <div class="grid">
        {#each visibleClips as clip (clip.id)}
          <article class="card" style={`border-top: 3px solid ${clip.color}`}>
            <div class="card-head">
              <h2>{clip.name}</h2>
              {#if clip.hotkey}
                <span class="badge">{clip.hotkey}</span>
              {/if}
            </div>
            <p class="meta">
              {clip.seconds.toFixed(2)} s · {clip.sourceRate} Hz · {Math.round(clip.gain * 100)}%
              {#if clip.looping}· loop{/if}
              {#if clip.route !== 'both'}· {clip.route}{/if}
            </p>

            {#if clip.peaks.length > 0}
              <div class="waveform" aria-hidden="true">
                {#each clip.peaks as peak, idx (idx)}
                  <span
                    class="bar"
                    style={`height: ${Math.max(12, Math.min(100, peak * 100))}%; background: ${clip.color}`}
                  ></span>
                {/each}
              </div>
            {/if}

            <div class="card-actions">
              <button onclick={() => handlePlay(clip.id)}>{STRINGS.soundboard.play}</button>
              <button class="secondary" onclick={() => handleStop(clip.id)}>
                {STRINGS.soundboard.stop}
              </button>
              <button class="secondary" onclick={() => startEdit(clip)}>
                {STRINGS.soundboard.edit}
              </button>
              <button class="secondary" onclick={() => handleRemove(clip.id)}>
                {STRINGS.soundboard.remove}
              </button>
            </div>

            {#if editingId === clip.id}
              <div class="editor">
                <label>
                  {STRINGS.soundboard.fields.name}
                  <input type="text" bind:value={draftName} />
                </label>
                <label>
                  {STRINGS.soundboard.fields.gain} ({Math.round(draftGain * 100)}%)
                  <input type="range" min="0" max="2" step="0.05" bind:value={draftGain} />
                </label>
                <div class="editor-row">
                  <label>
                    {STRINGS.soundboard.fields.retrigger}
                    <select bind:value={draftRetrigger}>
                      <option value="restart">Restart</option>
                      <option value="ignore">Ignore</option>
                      <option value="overlap">Overlap</option>
                    </select>
                  </label>
                  <label>
                    {STRINGS.soundboard.fields.route}
                    <select bind:value={draftRoute}>
                      <option value="both">Both</option>
                      <option value="monitor">Monitor</option>
                      <option value="virtual">Virtual</option>
                    </select>
                  </label>
                </div>
                <div class="editor-row">
                  <label>
                    {STRINGS.soundboard.fields.page}
                    <input type="number" min="0" max="99" bind:value={draftPage} />
                  </label>
                  <label>
                    {STRINGS.soundboard.fields.color}
                    <input type="color" bind:value={draftColor} />
                  </label>
                </div>
                <label>
                  {STRINGS.soundboard.fields.hotkey}
                  <input type="text" placeholder="e.g. CmdOrCtrl+1" bind:value={draftHotkey} />
                </label>
                <label class="checkbox">
                  <input type="checkbox" bind:checked={draftLooping} />
                  <span>{STRINGS.soundboard.fields.looping}</span>
                </label>
                <div class="card-actions">
                  <button onclick={() => saveEdit(clip.id)}>{STRINGS.soundboard.save}</button>
                  <button class="secondary" onclick={() => (editingId = null)}>
                    {STRINGS.soundboard.cancel}
                  </button>
                </div>
              </div>
            {/if}
          </article>
        {/each}
      </div>
    {/if}
  {/if}
</section>

<style>
  section {
    border-radius: 10px;
    padding: 0.25rem;
    transition: outline 0.15s;
  }
  .drop-active {
    outline: 2px dashed #2d6cdf;
    outline-offset: 6px;
  }
  .toolbar,
  .controls {
    display: flex;
    flex-wrap: wrap;
    justify-content: space-between;
    align-items: center;
    gap: 0.75rem;
    margin-bottom: 1rem;
  }
  .switch,
  .checkbox {
    display: flex;
    flex-direction: row;
    align-items: center;
    gap: 0.45rem;
    font-size: 0.85rem;
    color: #e4e7eb;
  }
  .panic-group,
  .import-row {
    display: flex;
    align-items: center;
    gap: 0.5rem;
  }
  .hotkey-input {
    width: 170px;
  }
  .search {
    min-width: 190px;
  }
  .hint {
    color: #9aa0a6;
    font-size: 0.75rem;
  }
  .pages {
    display: flex;
    gap: 0.4rem;
    margin-bottom: 0.9rem;
    flex-wrap: wrap;
  }
  .page-tab {
    background: #252930;
    color: #c4c9d0;
    padding: 0.3rem 0.65rem;
    font-size: 0.78rem;
  }
  .page-tab.active-page {
    background: #2d6cdf;
    color: white;
  }
  .grid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(210px, 1fr));
    gap: 0.75rem;
  }
  .card {
    background: #1e2126;
    border: 1px solid #2c3138;
    border-radius: 10px;
    padding: 0.75rem;
    display: flex;
    flex-direction: column;
    gap: 0.5rem;
  }
  .card-head {
    display: flex;
    justify-content: space-between;
    align-items: flex-start;
    gap: 0.4rem;
  }
  .card h2 {
    font-size: 0.85rem;
    margin: 0;
    word-break: break-word;
  }
  .badge {
    background: #2c3138;
    color: #cfd5dc;
    border-radius: 4px;
    padding: 0.1rem 0.35rem;
    font-size: 0.68rem;
    white-space: nowrap;
  }
  .meta {
    color: #9aa0a6;
    font-size: 0.74rem;
    margin: 0;
  }
  .waveform {
    display: flex;
    align-items: flex-end;
    gap: 2px;
    height: 22px;
  }
  .bar {
    flex: 1;
    border-radius: 1px;
    opacity: 0.8;
  }
  .card-actions {
    display: flex;
    flex-wrap: wrap;
    gap: 0.35rem;
  }
  .editor {
    border-top: 1px solid #2c3138;
    padding-top: 0.55rem;
    display: flex;
    flex-direction: column;
    gap: 0.45rem;
  }
  .editor-row {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 0.45rem;
  }
  .empty {
    color: #9aa0a6;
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
  button:disabled {
    background: #3a3f44;
    cursor: default;
  }
  button.secondary {
    background: #3a3f44;
  }
  button.panic {
    background: #b3261e;
  }
  label {
    display: flex;
    flex-direction: column;
    gap: 0.2rem;
    font-size: 0.72rem;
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
</style>
