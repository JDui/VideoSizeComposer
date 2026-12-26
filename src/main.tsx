import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { defaultPreferences, loadPreferences } from "./tauri";
import type { AppPreferences } from "./types";
import "./styles.css";

async function bootstrap() {
  // Read the portable config once, before StrictMode mounts the workbench.
  // A failed or stalled preference read must still leave a usable window.
  let preferences = defaultPreferences;
  let preferencesError = "";
  let timeout: number | undefined;
  try {
    preferences = await Promise.race([
      loadPreferences(),
      new Promise<AppPreferences>((_, reject) => {
        timeout = window.setTimeout(() => reject(new Error("读取偏好设置超时")), 5000);
      })
    ]);
  } catch (error) {
    preferencesError = `已使用默认偏好设置。${error instanceof Error ? error.message : String(error)}`;
  } finally {
    window.clearTimeout(timeout);
  }
  ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
    <React.StrictMode>
      <App initialPreferences={preferences} preferencesError={preferencesError} />
    </React.StrictMode>
  );
}

void bootstrap();
