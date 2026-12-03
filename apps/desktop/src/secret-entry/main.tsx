// The entry point of the secret-entry window (`secret-entry.html`). It imports React, the window's
// own component and client, and the shared rules: never the plugin host, the Obsidian shim or any
// feature (`tests/secret-entry-window.test.tsx` walks the import graph).
import React from "react";
import ReactDOM from "react-dom/client";
import { tauriEntryClient } from "./client";
import { SecretEntry } from "./secret-entry";
import "./secret-entry.css";

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <SecretEntry client={tauriEntryClient} />
  </React.StrictMode>,
);
