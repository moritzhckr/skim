<script lang="ts">
  // Fork: root for pop-out reader windows (double-click a row in the list).
  // Minimal boot like ComposeRoot, then the normal reading pane pinned to one
  // thread. Actions (reply, archive, …) go through the same store and queue.
  import ReadingPane from "./components/ReadingPane.svelte";
  import WindowControls from "./components/WindowControls.svelte";
  import { api } from "./lib/api";
  import { setLocale } from "./lib/i18n/index.svelte";
  import { mail } from "./lib/stores/mail.svelte";
  import { ui } from "./lib/stores/ui.svelte";

  let { folderId, threadId }: { folderId: number; threadId: number } = $props();
  let ready = $state(false);

  $effect(() => {
    void (async () => {
      try {
        const settings = await api.getSettings();
        if (settings.locale) await setLocale(settings.locale as never);
        ui.hydrate(settings.theme);
      } catch {
        // best effort
      }
      await mail.openStandalone(folderId, threadId);
      ready = true;
    })();
  });

  const title = $derived(mail.selectedThread?.subject || "Skim");

  $effect(() => {
    void (async () => {
      const { getCurrentWindow } = await import("@tauri-apps/api/window");
      await getCurrentWindow().setTitle(title);
    })();
  });

  async function onKeydown(e: KeyboardEvent) {
    if (e.key === "Escape") {
      const { getCurrentWindow } = await import("@tauri-apps/api/window");
      await getCurrentWindow().close();
    }
  }
</script>

<svelte:window onkeydown={onKeydown} />

<div class="window">
  <WindowControls {title} />
  {#if ready}
    <main class="pane"><ReadingPane /></main>
  {/if}
</div>

<style>
  .window {
    height: 100vh;
    display: flex;
    flex-direction: column;
    background: var(--bg);
    color: var(--text);
  }
  .pane {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }
</style>
