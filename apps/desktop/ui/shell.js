const invoke = window.__TAURI__.core.invoke;

const setupEl = document.getElementById("setup");
const barEl = document.getElementById("bar");
const errorEl = document.getElementById("setup-error");
const relayEl = document.getElementById("relay");
const lanEl = document.getElementById("lan");
const adminBtn = document.getElementById("btn-admin");
const userBtn = document.getElementById("btn-user");

function showSetup() {
  setupEl.classList.remove("hidden");
  barEl.classList.add("hidden");
}

function showBar(state) {
  setupEl.classList.add("hidden");
  barEl.classList.remove("hidden");
  applyState(state);
}

function applyState(state) {
  relayEl.textContent = state.relay_url || "";
  lanEl.checked = Boolean(state.lan);
  const admin = state.portal !== "user";
  adminBtn.classList.toggle("active", admin);
  userBtn.classList.toggle("active", !admin);
}

async function refresh() {
  const state = await invoke("desktop_state");
  if (state.needs_setup) {
    showSetup();
  } else {
    showBar(state);
  }
}

document.getElementById("setup-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  errorEl.hidden = true;
  try {
    const state = await invoke("complete_setup", {
      password: document.getElementById("password").value,
      confirm: document.getElementById("confirm").value,
    });
    showBar(state);
  } catch (err) {
    errorEl.hidden = false;
    errorEl.textContent = String(err);
  }
});

adminBtn.addEventListener("click", async () => {
  applyState(await invoke("switch_portal", { portal: "admin" }));
});

userBtn.addEventListener("click", async () => {
  applyState(await invoke("switch_portal", { portal: "user" }));
});

lanEl.addEventListener("change", async () => {
  lanEl.disabled = true;
  try {
    applyState(await invoke("set_lan", { enabled: lanEl.checked }));
  } catch (err) {
    lanEl.checked = !lanEl.checked;
    alert(String(err));
  } finally {
    lanEl.disabled = false;
  }
});

refresh().catch((err) => {
  showSetup();
  errorEl.hidden = false;
  errorEl.textContent = String(err);
});
