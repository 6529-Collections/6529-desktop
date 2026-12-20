// OWNER: auto-update
//
// 6529 Desktop downloads, checks and installs its own updates, the way the
// 6529 Validator does (owner decision for 0.1.0-rc.3: "exact same model as
// the validator uses"; docs/updates.md, section 9, maps each step).
//
// | Module | Contents |
// | --- | --- |
// | `policy` | what a verified list lets this build install (the validator's `offered`, `assess`, `may_go_back`, `between`) |
// | `machine` | the state and its decisions: spread, retries, tries, probation, going back (pure) |
// | `download` | the resumable, size-bounded download from the site's route |
// | `osverify` | Authenticode (Windows) and codesign/Gatekeeper (macOS) checks of the file and of this build |
// | `apply` | the NSIS update (Windows) and the bundle swap (macOS), behind `Apply` |
// | `run` | the steps in order over all of the above |
// | `status` | the state the page shows, in the release standard's words (U1 to U15) |
// | `hooks` | rehearsal builds only: shorter waits, a moved hold, a failing start, loopback http |
//
// Compiled in every build and tested; it acts only in a build with the
// Cargo feature `auto-install` (production packaging), and there only when
// the running program is itself signed by 6529 (osverify::FileCheck::
// running_build): a development or unsigned build never installs anything.

#![cfg_attr(not(feature = "auto-install"), allow(dead_code))]

pub mod apply;
pub mod download;
pub mod hooks;
pub mod machine;
pub mod osverify;
pub mod policy;
pub mod run;
pub mod status;

#[cfg(test)]
mod tests;
