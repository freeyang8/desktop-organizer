import "./boot";
import { report } from "./boot";
import React from "react";
import ReactDOM from "react-dom/client";

report("main: react loaded");

(async () => {
  try {
    report("main: importing ./App ...");
    const mod = await import("./App");
    report("main: ./App imported");
    const App = mod.default;
    report(`main: App type = ${typeof App}`);
    const root = document.getElementById("root");
    report(`main: root element = ${root ? "found" : "MISSING"}`);
    ReactDOM.createRoot(root as HTMLElement).render(
      <React.StrictMode>
        <App />
      </React.StrictMode>,
    );
    report("main: render() invoked");
  } catch (e) {
    report(
      `main: FAILED ${e instanceof Error ? `${e.message}\n${e.stack ?? ""}` : String(e)}`,
    );
  }
})();
