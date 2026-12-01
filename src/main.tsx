import React from "react";
import ReactDOM from "react-dom/client";

import App from "./App";
import { installAppGuards } from "./lib/shortcuts";
import { installPromptListener } from "./stores/prompts";
import "./index.css";

installAppGuards();
installPromptListener();

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>,
);
