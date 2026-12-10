<script>
  import { onMount } from 'svelte';
  import { invoke } from '@tauri-apps/api/core';
  import { open } from '@tauri-apps/plugin-dialog';

  let clips = $state([]);
  let status = $state('Import audio files to build your soundboard.');
  let busy = $state(false);

  onMount(async () => {
    try {
      const result = await invoke('restore_clips');
      clips = result.clips;
      if (result.skipped.length > 0) {
        status = `Skipped missing files: ${result.skipped.join(', ')}`;
      } else if (clips.length > 0) {
        status = `Restored ${clips.length} clip(s) from your library.`;
      }
    } catch (error) {
      status = `Restore failed: ${error}`;
    }
  });

  async function removeClip(id) {
    try {
      await invoke('remove_clip', { id });
      clips = clips.filter((clip) => clip.id !== id);
    } catch (error) {
      status = `Remove failed: ${error}`;
    }
  }

  async function chooseFiles() {
    const selected = await open({
      multiple: true,
      filters: [
        {
          name: 'Audio',
          extensions: ['wav', 'mp3', 'flac', 'ogg', 'm4a', 'aac', 'aiff', 'caf'],
        },
      ],
    });
    if (!Array.isArray(selected) || selected.length === 0) return;

    busy = true;
    for (const path of selected) {
      try {
        const info = await invoke('import_clip', { path });
        clips.push(info);
        status = `Imported ${info.name}`;
      } catch (error) {
        status = `Import failed: ${error}`;
      }
    }
    busy = false;
  }

  async function play(id) {
    try {
      await invoke('play_clip', { id });
    } catch (error) {
      status = `Playback failed: ${error}`;
    }
  }

  async function stop(id) {
    try {
      await invoke('stop_clip', { id });
    } catch (error) {
      status = `Stop failed: ${error}`;
    }
  }

  async function stopAll() {
    try {
      await invoke('stop_all');
      status = 'Stopped all clips.';
    } catch (error) {
      status = `Stop all failed: ${error}`;
    }
  }
</script>

<main>
  <header>
    <div>
      <h1>Aulity</h1>
      <p class="subtitle">Soundboard</p>
    </div>
    <button class="panic" onclick={stopAll} disabled={clips.length === 0}>Stop all</button>
  </header>

  <div class="row">
    <button onclick={chooseFiles} disabled={busy}>Import audio…</button>
  </div>

  {#if clips.length === 0}
    <p class="empty">No clips yet. Import one or more audio files.</p>
  {:else}
    <div class="grid">
      {#each clips as clip (clip.id)}
        <article class="card">
          <h2>{clip.name}</h2>
          <p>{clip.seconds.toFixed(2)} s · {clip.sourceRate} Hz</p>
          <div class="card-actions">
            <button onclick={() => play(clip.id)}>Play</button>
            <button class="secondary" onclick={() => stop(clip.id)}>Stop</button>
            <button class="secondary" onclick={() => removeClip(clip.id)}>Remove</button>
          </div>
        </article>
      {/each}
    </div>
  {/if}

  <p class="status">{status}</p>
</main>

<style>
  :root {
    color-scheme: dark;
    font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', sans-serif;
  }
  main {
    max-width: 720px;
    margin: 2rem auto;
    padding: 0 1.5rem;
  }
  header {
    display: flex;
    justify-content: space-between;
    align-items: center;
  }
  h1 {
    font-size: 1.5rem;
    margin: 0;
  }
  .subtitle {
    color: #9aa0a6;
    margin: 0.15rem 0 0;
    font-size: 0.85rem;
  }
  .row {
    margin: 1.25rem 0;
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
  button.panic {
    background: #b3261e;
  }
  .grid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(160px, 1fr));
    gap: 0.75rem;
  }
  .card {
    background: #1e2126;
    border: 1px solid #2c3138;
    border-radius: 10px;
    padding: 0.75rem;
  }
  .card h2 {
    font-size: 0.85rem;
    margin: 0 0 0.35rem;
    word-break: break-word;
  }
  .card p {
    color: #9aa0a6;
    font-size: 0.75rem;
    margin: 0 0 0.6rem;
  }
  .card-actions {
    display: flex;
    gap: 0.4rem;
  }
  .empty {
    color: #9aa0a6;
  }
  .status {
    margin-top: 1.25rem;
    font-size: 0.85rem;
    color: #9aa0a6;
  }
</style>
