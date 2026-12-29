// OWNER: scaffold
//
// Builds the bridge initialization script from `bridge-js/*.js`. Shared by
// `build.rs` (via `include!`) and the unit tests in `src/bridge/mod.rs` (via
// `#[path]`), so keep it free of crate imports.
//
// Output shape:
//
//   (function (appPort) {
//     "use strict";
//     if (<a frame, not the top-level document>) return;
//     if (<not the app origin>) return;
//     try { <00-core.js> } catch (e) { console.error(...) }
//     try { <10-....js>  } catch (e) { console.error(...) }
//   })
// The host calls this function with the selected port before the page loads.
//
// The frame check comes first: the bridge belongs to the main window's
// top-level document only (docs/frames.md). WebView2 runs initialization
// scripts in every frame whatever Tauri asks, so the script must check itself.
//
// Each file runs in its own `try` block, so its `const`/`let` declarations
// stay private to that file and one failing file does not stop the others.
// `var` declarations (as in 00-core.js) are shared by every later file but
// never become globals.

/// Reads every `*.js` file directly inside `dir`, sorted by file name.
#[allow(dead_code)]
pub fn read_bridge_dir(dir: &std::path::Path) -> std::io::Result<Vec<(String, String)>> {
  let mut files = Vec::new();
  for entry in std::fs::read_dir(dir)? {
    let entry = entry?;
    let path = entry.path();
    if !entry.file_type()?.is_file() || path.extension().and_then(|e| e.to_str()) != Some("js") {
      continue;
    }
    let name = entry.file_name().to_string_lossy().into_owned();
    let source = std::fs::read_to_string(&path)?;
    files.push((name, source));
  }
  files.sort_by(|a, b| a.0.cmp(&b.0));
  Ok(files)
}

/// Concatenates `(file name, source)` pairs, in the order given, into one
/// function that takes the selected port as a string.
pub fn concat_bridge_sources(files: &[(String, String)]) -> String {
  let mut out = String::from(
    "// 6529 Desktop bridge. Generated at build time from bridge-js/*.js; do not edit.\n\
     (function (appPort) {\n\
     \"use strict\";\n\
     if (window.top !== window.self) return;\n\
     if (window.location.protocol !== \"http:\" || window.location.hostname !== \"localhost\" || window.location.port !== appPort) return;\n",
  );
  for (name, source) in files {
    let label = name.replace(['\\', '"', '\n', '\r'], "_");
    out.push_str(&format!("// ---- bridge-js/{label} ----\ntry {{\n"));
    out.push_str(source.trim_end());
    out.push_str(&format!(
      "\n}} catch (e) {{\n  console.error(\"[6529 Desktop] bridge-js/{label} failed\", e);\n}}\n"
    ));
  }
  out.push_str("})");
  out
}
