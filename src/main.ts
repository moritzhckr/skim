import "@fontsource-variable/hanken-grotesk";
import "@fontsource/ibm-plex-mono/400.css";
import "@fontsource/ibm-plex-mono/500.css";
import "@fontsource/ibm-plex-mono/600.css";
import "./styles/tokens.css";
import "./styles/base.css";
import "./styles/fork.css";
import { mount } from "svelte";
import AiChatRoot from "./AiChatRoot.svelte";
import App from "./App.svelte";
import ComposeRoot from "./ComposeRoot.svelte";
import ReadRoot from "./ReadRoot.svelte";
import { reportError } from "./lib/api";

// A windowed release build has no stderr and no devtools, so a script error or
// a rejected promise with no handler leaves nothing behind at all — the app
// just stops working and there is nothing to look at afterwards. Send both to
// the log file that sits next to the panic log.
window.addEventListener("error", (e) => reportError("error", e.error ?? e.message));
window.addEventListener("unhandledrejection", (e) => reportError("unhandledrejection", e.reason));

// Suppress the WebView2 default context menu (Back / Reload / Save as / Print…):
// it leaks the browser underneath and has no place in a native mail client.
// Editable fields keep their menu so right-click paste/copy still works.
document.addEventListener("contextmenu", (e) => {
  const el = e.target;
  const editable =
    el instanceof HTMLInputElement ||
    el instanceof HTMLTextAreaElement ||
    (el instanceof HTMLElement && el.isContentEditable);
  if (!editable) e.preventDefault();
});

const composeMatch = window.location.hash.match(/^#\/compose\/(\d+)$/);
const chatMatch = window.location.hash.match(/^#\/chat\/(\d+)$/);
// Fork: pop-out reader (folder ids can be negative: unified virtual folders).
const readMatch = window.location.hash.match(/^#\/read\/(-?\d+)\/(\d+)$/);

const target = document.getElementById("app")!;
const app = composeMatch
  ? mount(ComposeRoot, { target, props: { draftId: Number(composeMatch[1]) } })
  : chatMatch
    ? mount(AiChatRoot, { target, props: { sessionId: Number(chatMatch[1]) } })
    : readMatch
      ? mount(ReadRoot, {
          target,
          props: { folderId: Number(readMatch[1]), threadId: Number(readMatch[2]) },
        })
      : mount(App, { target });

export default app;
