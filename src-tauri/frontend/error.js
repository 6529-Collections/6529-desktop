// The host puts the error text in the URL fragment.
// Keep the generic advice hidden when the host supplies a port instruction.
if (window.location.search !== "?port") {
  document.querySelector("main h1").hidden = false;
  document.querySelector("main p").hidden = false;
  document.querySelector("details").hidden = false;
  const excerpt = document.getElementById("excerpt");
  document.getElementById("redact").addEventListener("click", () => {
    excerpt.value = excerpt.value
      .replace(/^.*\b(?:authorization|cookies?|password|token|secret|bearer|api[_-]?key|private[_-]?key)\b.*$/gim, "[private line]")
      .replace(/(?:https?|wss?):\/\/\S+/gi, "[URL]")
      .replace(/(?:[a-z]:[\\/]users[\\/]|\/(?:home|Users)\/)[^\\/\r\n]+/gi, "[home]")
      .replace(/\b0x[a-f0-9]{40,}\b/gi, "[address or ID]")
      .replace(/[^\s@]{1,128}@[^\s@]+/g, "[email]")
      .replace(/\b(?:\d{1,3}\.){3}\d{1,3}\b/g, "[IP]");
    document.getElementById("review").textContent = "Check the remaining text before sharing it.";
    excerpt.focus();
  });
}
const detail = document.getElementById("detail");
try {
  detail.textContent = decodeURIComponent(window.location.hash.slice(1));
} catch {
  detail.textContent = window.location.hash.slice(1);
}
