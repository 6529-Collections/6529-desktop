// The host puts the error text in the URL fragment.
// Keep the generic advice hidden when the host supplies a port instruction.
if (window.location.search !== "?port") {
  document.querySelector("main h1").hidden = false;
  document.querySelector("main p").hidden = false;
}
const detail = document.getElementById("detail");
try {
  detail.textContent = decodeURIComponent(window.location.hash.slice(1));
} catch {
  detail.textContent = window.location.hash.slice(1);
}
