// Keep the recovery instructions in the bundled page. The host selects one by code.
const recovery = new Map([
  ["?unreadable", "6529 Desktop can't read its settings. Nothing has been deleted. Restart your computer, then open 6529 Desktop again."],
  ["?missing", "A 6529 Desktop setting is missing, so it stopped to protect your chats. Don't uninstall 6529 Desktop or delete its files. Contact the 6529 team for help."],
  ["?invalid", "A 6529 Desktop setting is damaged, so it stopped to protect your chats. Don't uninstall 6529 Desktop or delete its files. Contact the 6529 team for help."],
  ["?disk-full", "6529 Desktop can't save its settings. Check that your disk isn't full, then open 6529 Desktop again."],
  ["?save", "6529 Desktop can't save its settings. Check that you can write to the app data folder, then open 6529 Desktop again."],
  ["?no-port", "No connection is free for 6529 Desktop to start on. Restart your computer, then open 6529 Desktop again."],
  ["?busy", "Another program is using the connection 6529 Desktop needs. Nothing has been deleted. Check web-server.log for the port number. Close that program or restart your computer, then open 6529 Desktop again."],
  ["?reserved", "Your computer won't let 6529 Desktop use its saved port. Restart your computer, then open 6529 Desktop again."],
]);
const code = window.location.search;
const message = recovery.has(code)
  ? window.startupText?.[code.slice(1)] || recovery.get(code)
  : undefined;
if (!message || window.location.search === "?busy") {
  document.getElementById("logs").hidden = false;
}
if (message) {
  const detail = document.getElementById("detail");
  window.recoveryKey = code.slice(1);
  detail.textContent = message;
  detail.hidden = false;
} else {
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
    document.getElementById("review").textContent = window.startupText?.review || "Check the remaining text before sharing it.";
    excerpt.focus();
  });
}
