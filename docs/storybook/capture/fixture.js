(() => {
  "use strict";

  const stage = document.querySelector("#stage");
  const screen = new URLSearchParams(location.search).get("screen") || "WEB-07";
  const activationScreens = new Set(["WEB-14", "WEB-15"]);

  async function activationFixture() {
    const [markup, css] = await Promise.all([
      fetch("../../../rust/tonk-ui/src/activate.html").then((response) => response.text()),
      fetch("../../../rust/tonk-ui/src/account.css").then((response) => response.text()),
    ]);
    const style = document.createElement("style");
    style.textContent = css;
    document.head.append(style);
    const host = document.createElement("tonk-activate");
    host.innerHTML = markup;
    stage.append(host);
    const confirm = host.querySelector("#activate-confirm");
    const done = host.querySelector("#activate-done");
    if (screen === "WEB-14") {
      confirm.hidden = false;
      done.hidden = true;
    } else {
      confirm.hidden = true;
      done.hidden = false;
    }
  }

  async function cliFixture() {
    const response = await fetch(`cli/${screen.toLocaleLowerCase()}.txt`);
    if (!response.ok) throw new Error(`No CLI transcript for ${screen}`);
    const transcript = await response.text();
    stage.className = "terminal-stage";
    const window = document.createElement("section");
    window.className = "terminal-window";
    window.setAttribute("aria-label", `${screen} terminal capture`);
    const titlebar = document.createElement("div");
    titlebar.className = "terminal-titlebar";
    titlebar.innerHTML = '<span class="terminal-dot"></span><span class="terminal-dot"></span><span class="terminal-dot"></span><span class="terminal-title">tonk · 96 columns</span>';
    const pre = document.createElement("pre");
    pre.textContent = transcript;
    window.append(titlebar, pre);
    stage.append(window);
  }

  const load = activationScreens.has(screen)
    ? activationFixture()
    : screen.startsWith("CLI-")
      ? cliFixture()
      : Promise.reject(new Error(`${screen} must be captured from the running product`));

  load.then(() => document.documentElement.setAttribute("data-ready", "true"))
    .catch((error) => {
      stage.innerHTML = `<p class="fixture-error">${error.message}</p>`;
      document.documentElement.setAttribute("data-ready", "error");
    });
})();
