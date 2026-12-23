import { App } from "./app.ts";
import { connect, type PageEvent } from "./bridge.ts";

declare global {
  interface Window {
    /** Only there during a self-test. */
    webkit?: { messageHandlers?: { probe?: { postMessage(message: string): void } } };
  }
}

const find = (id: string) => document.getElementById(id) as HTMLElement;

// WebKit's menu for the empty margins offers Reload, which would throw away unsaved work. Inside
// the text its menu has spelling suggestions, so that one stays.
document.addEventListener("contextmenu", (event) => {
  if (!(event.target instanceof Element && event.target.closest(".cm-content"))) {
    event.preventDefault();
  }
});
// A file dropped outside the text would otherwise try to replace the page.
for (const type of ["dragover", "drop"] as const) {
  document.addEventListener(type, (event) => event.preventDefault());
}

let app: App | null = null;
const early: PageEvent[] = [];
const welcome = await connect((event) => (app ? app.handle(event) : early.push(event)));
const nonce = document.querySelector<HTMLMetaElement>('meta[name="style-nonce"]')?.content ?? "";
app = new App(
  welcome.document,
  { editor: find("editor"), banner: find("banner"), detached: find("detached") },
  nonce,
);
app.view.focus();
for (const event of early) app.handle(event);
window.webkit?.messageHandlers?.probe?.postMessage("shown");

if (welcome.self_test) {
  const { run } = await import("./selftest.ts");
  await run(app);
}
