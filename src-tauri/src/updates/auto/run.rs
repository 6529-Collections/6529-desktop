// OWNER: auto-update
//
// The automatic update's steps, start to end, over the pure decisions
// (policy.rs, machine.rs) and the effects behind traits (download.rs,
// osverify.rs `FileCheck`, apply.rs `Apply`), so tests drive the whole of
// it with fakes. The bridge (src/bridge/updater.rs) calls these from a
// background thread and turns the answers into page events.
//
// Order of checks before anything runs, every time:
//   signed list verified (fetch.rs, check.rs) -> policy::offered (listed,
//   newer, fresh, not unsafe, not below the minimum, one installer for
//   this platform) -> this build is 6529's signed release -> download into
//   the private staging folder, size and SHA-256 equal to the list ->
//   the OS signature of the file names 6529 -> (install) size, SHA-256 and
//   OS signature again, the install location usable -> state saved as
//   Installing -> the installer runs.

use super::apply::Apply;
use super::download::{download_url, still_matches, sweep, DlError, Downloader};
use super::machine::{Ready, Start, State, Step};
use super::osverify::FileCheck;
use super::policy::{self, Back, Nothing, Plan, Platform};
use crate::updates::feed::Feed;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// One lock around every read-change-write of `auto.json`, in this process
/// (review finding 3): a settings change during a download is never undone
/// by the download's own save.
static STATE_LOCK: Mutex<()> = Mutex::new(());

pub struct Updater<'a> {
  /// The app's data folder: `<data>/update/auto.json` (the state).
  pub data_dir: PathBuf,
  /// The local (not roaming) data folder: downloads, the way back, the
  /// macOS mount point live in `<stage_dir>/update/` (review note 10).
  pub stage_dir: PathBuf,
  /// The signed list's address; downloads come from its folder.
  pub list_url: String,
  /// The running release.
  pub running: String,
  /// The channel the build was compiled to follow (`updates::channel()`).
  pub channel: &'static str,
  pub platform: Option<Platform>,
  pub check: &'a dyn FileCheck,
  pub apply: &'a dyn Apply,
  pub downloader: Downloader,
  /// The host log (one line per call).
  pub log: &'a (dyn Fn(&str) + Sync),
}

/// What a check of the list led to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
  Nothing(String),
  Waiting(u64),
  /// The installer is downloaded and checked.
  Ready(Ready),
  Failed(String),
}

impl Updater<'_> {
  pub fn update_dir(&self) -> PathBuf {
    self.data_dir.join("update")
  }
  fn stage_root(&self) -> PathBuf {
    self.stage_dir.join("update")
  }
  fn staging(&self) -> PathBuf {
    self.stage_root().join("download")
  }
  fn way_back_dir(&self) -> PathBuf {
    self.stage_root().join("way-back")
  }
  fn state_path(&self) -> PathBuf {
    self.update_dir().join("auto.json")
  }
  fn backup_path(&self) -> PathBuf {
    self.update_dir().join("auto.json.bak")
  }

  /// The saved state. A damaged file falls back to the last good copy
  /// (`auto.json.bak`); with neither readable, automatic installs are off
  /// until the user turns them on (review note 13). Both are logged.
  pub fn load(&self) -> State {
    let read = |p: &Path| -> Option<Result<State, String>> {
      let b = match std::fs::read(p) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => return Some(Err(e.to_string())),
      };
      Some(serde_json::from_slice(&b).map_err(|e| e.to_string()))
    };
    match read(&self.state_path()) {
      None if read(&self.backup_path()).is_none() => State::default(),
      None => State {
        auto: false,
        ..read(&self.backup_path())
          .and_then(Result::ok)
          .unwrap_or_default()
      },
      Some(Ok(s)) => s,
      Some(Err(e)) => match read(&self.backup_path()) {
        Some(Ok(s)) => {
          (self.log)(&format!(
            "the update state is damaged ({e}); the last good copy is used"
          ));
          State { auto: false, ..s }
        }
        _ => {
          (self.log)(&format!(
            "the update state and its copy are damaged ({e}); automatic installs are off until turned on again"
          ));
          State {
            auto: false,
            ..State::default()
          }
        }
      },
    }
  }

  fn write(&self, s: &State) -> Result<(), String> {
    let path = self.state_path();
    let dir = self.update_dir();
    let fail = |e: std::io::Error| format!("the update state couldn't be saved ({e})");
    std::fs::create_dir_all(&dir).map_err(fail)?;
    // Keep the copy on disk as the last good one, if it reads.
    if std::fs::read(&path)
      .ok()
      .is_some_and(|b| serde_json::from_slice::<State>(&b).is_ok())
    {
      let _ = std::fs::copy(&path, self.backup_path());
    }
    let tmp = dir.join("auto.json.tmp");
    {
      let mut f = std::fs::File::create(&tmp).map_err(fail)?;
      f.write_all(&serde_json::to_vec_pretty(s).unwrap_or_default())
        .map_err(fail)?;
      f.sync_all().map_err(fail)?;
    }
    std::fs::rename(&tmp, &path).map_err(fail)
  }

  /// Reads, changes and saves the state under the lock.
  pub fn edit<T>(&self, f: impl FnOnce(&mut State) -> T) -> Result<T, String> {
    let _g = STATE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut s = self.load();
    let out = f(&mut s);
    self.write(&s)?;
    Ok(out)
  }

  /// Saves `s` whole (tests and set-up only; everything else uses `edit`).
  pub fn save(&self, s: &State) -> Result<(), String> {
    let _g = STATE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    self.write(s)
  }

  pub fn plan(&self, feed: &Feed, now: u64) -> Result<Plan, Nothing> {
    let platform = self
      .platform
      .ok_or_else(|| Nothing::NotAllowed("this system has no automatic updates".into()))?;
    policy::offered_for(feed, &self.running, self.channel, platform, now)
  }

  /// After a verified list (`user`: "Update now"). The decision and its
  /// result are each saved under the lock; the download runs without it,
  /// and its result touches only the download's own fields (never the
  /// switches).
  pub fn on_list(
    &self,
    feed: &Feed,
    now: u64,
    user: bool,
    rng: &mut dyn FnMut(u64) -> u64,
    progress: &mut dyn FnMut(u64, u64),
  ) -> Outcome {
    let plan = self.plan(feed, now);
    // A copy that can't install where it runs (macOS: from the disk image,
    // translocated, a folder it can't write) downloads nothing either (seen
    // in the macOS rehearsal: 160 MB fetched and "ready" from the disk
    // image); the state shows U14.
    if plan.is_ok() {
      if let Err(why) = self.apply.can_install() {
        return Outcome::Nothing(why);
      }
    }
    let decided = self.edit(|s| {
      let step = s.on_plan(plan.as_ref().ok(), now, user, rng);
      (step, s.ready.clone())
    });
    let (step, ready) = match decided {
      Ok(x) => x,
      Err(e) => return Outcome::Failed(e),
    };
    match step {
      Step::Nothing(why) => Outcome::Nothing(match &plan {
        Err(n) => n.to_string(),
        Ok(_) => why.to_string(),
      }),
      Step::Wait(t) => Outcome::Waiting(t),
      Step::Ready => {
        if let Ok(p) = &plan {
          if let Err(e) = self.verify_recovery(p, &self.load()) {
            let _ = self.edit(|s| s.ready = None);
            return Outcome::Failed(e);
          }
        }
        ready.map_or_else(
          || Outcome::Nothing("nothing downloaded".into()),
          Outcome::Ready,
        )
      }
      Step::Download => match plan.as_ref() {
        Ok(p) => {
          let result = self.download(p, progress);
          let saved = self.edit(|s| match &result {
            Ok(way_back) => s.downloaded(p, way_back.clone()),
            Err(_) => s.download_failed(now, rng),
          });
          match (result, saved) {
            (_, Err(e)) => Outcome::Failed(e),
            (Ok(_), Ok(())) => Outcome::Ready(Ready::of(&p.version, &p.file)),
            (Err(why), Ok(())) => Outcome::Failed(why),
          }
        }
        Err(n) => Outcome::Nothing(n.to_string()),
      },
    }
  }

  /// Downloads and checks the plan's installer, and on Windows, when a
  /// failed probation may go back, the running release's installer too.
  fn download(
    &self,
    plan: &Plan,
    progress: &mut dyn FnMut(u64, u64),
  ) -> Result<Option<Ready>, String> {
    self
      .check
      .running_build()
      .map_err(|e| format!("this build does not update itself: {e}"))?;
    self.apply.verify_source(plan)?;
    self.fetch_checked(&self.staging(), &plan.version, &plan.file, progress)?;
    sweep(&self.staging(), &[plan.file.name.as_str()]);
    if self.platform == Some(Platform::LinuxX64) {
      let local = plan
        .from_file
        .as_ref()
        .ok_or("This AppImage is missing from the release list")?;
      return Ok(Some(Ready::of(&plan.from, local)));
    }
    let wants_way_back = plan.back == Back::Yes && self.platform == Some(Platform::WindowsX64);
    if !wants_way_back {
      return Ok(None);
    }
    let from = plan
      .from_file
      .as_ref()
      .ok_or("the list names no installer of the running release, so the way back can't be kept")?;
    self.fetch_checked(&self.way_back_dir(), &plan.from, from, &mut |_, _| {})?;
    sweep(&self.way_back_dir(), &[from.name.as_str()]);
    Ok(Some(Ready::of(&plan.from, from)))
  }

  fn fetch_checked(
    &self,
    dir: &Path,
    version: &str,
    file: &crate::updates::feed::ReleaseFile,
    progress: &mut dyn FnMut(u64, u64),
  ) -> Result<PathBuf, String> {
    let url = download_url(&self.list_url, version, &file.name)
      .ok_or("the download address can't be made")?;
    let path = self
      .downloader
      .fetch(&url, dir, file, progress)
      .map_err(|e: DlError| e.to_string())?;
    if let Err(e) = self.check.installer(&path) {
      let _ = std::fs::remove_file(&path);
      return Err(format!("{}: {e}", file.name));
    }
    Ok(path)
  }

  /// Check the installed AppImage or saved Windows installer before offering a restart.
  fn verify_recovery(&self, plan: &Plan, s: &State) -> Result<(), String> {
    self.apply.verify_source(plan)?;
    if self.platform == Some(Platform::LinuxX64)
      && !matches!((&plan.from_file, &s.way_back), (Some(f), Some(w)) if w.is(&plan.from, f))
    {
      return Err("The release list changed since the last AppImage check".into());
    }
    if plan.back == Back::Yes && self.platform == Some(Platform::WindowsX64) {
      let wb = s.way_back.clone().ok_or("the way back is not kept")?;
      if !plan
        .from_file
        .as_ref()
        .is_some_and(|f| wb.is(&plan.from, f))
      {
        return Err("the kept way back is not the list's installer of the running release".into());
      }
      let wp = self.way_back_dir().join(&wb.name);
      if !still_matches(&wp, wb.size, &wb.sha256) || self.check.installer(&wp).is_err() {
        return Err("the way back changed since it was checked".into());
      }
    }
    Ok(())
  }

  /// On macOS and Linux the app can restart as soon as the exchange succeeds.
  pub fn install(&self, feed: &Feed, now: u64, relaunch: bool) -> Result<String, String> {
    let plan = self.plan(feed, now).map_err(|n| n.to_string())?;
    let s = self.load();
    let ready = s
      .ready
      .clone()
      .filter(|r| r.is(&plan.version, &plan.file))
      .ok_or("no checked download of this release")?;
    self.check.running_build()?;
    let path = self.staging().join(&ready.name);
    // Nothing else in the folder the installer runs from (review note 9).
    sweep(&self.staging(), &[ready.name.as_str()]);
    if !still_matches(&path, ready.size, &ready.sha256) {
      self.edit(|s| s.ready = None)?;
      return Err("the download changed since it was checked".into());
    }
    self.check.installer(&path)?;
    self.apply.can_install()?;
    self.verify_recovery(&plan, &s)?;
    self
      .edit(|s| s.begin_install(&plan, now))?
      .ok_or("an install is under way, or this release was refused")?;
    match self.apply.install(&path, &plan, relaunch) {
      Ok(()) => Ok(plan.version),
      Err(e) => {
        let _ = self.edit(|s| s.install_not_started(now, &e));
        Err(e)
      }
    }
  }

  /// Whether going back from `to` to `from` is still allowed by the list
  /// held now (review finding 5): fresh, adjacent, `from` still listed, not unsafe,
  /// not below the minimum; on Windows the kept installer must be the
  /// list's installer of `from`.
  fn back_allowed_now(&self, feed: Option<&Feed>, s: &State, from: &str, now: u64) -> bool {
    let Some(feed) = feed.filter(|f| policy::check_freshness(f, now).is_ok()) else {
      return false;
    };
    // The installed executable supplies the authority boundary. Stale
    // probation metadata cannot identify us as a pre-enforcement app.
    if policy::between(feed, from, &self.running) || !policy::may_go_back(feed, from, &self.running)
    {
      return false;
    }
    match self.platform {
      Some(Platform::WindowsX64) => {
        let listed = feed
          .releases
          .iter()
          .find(|r| r.version == from)
          .and_then(|r| Platform::WindowsX64.pick(r));
        matches!((listed, &s.way_back), (Some(f), Some(w)) if w.is(from, f))
      }
      _ => true,
    }
  }

  /// At every start: the probation, and the way back when it failed,
  /// checked against the list held now (`feed`). `Ok(true)`: the way back
  /// started; the app must quit (Windows) or restart (macOS and Linux).
  pub fn at_start(&self, feed: Option<&Feed>, now: u64) -> Result<bool, String> {
    if let Err(error) = self.apply.repair() {
      (self.log)(&format!(
        "could not prepare the older recovery copy ({error})"
      ));
    }
    let _g = STATE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut s = self.load();
    let wb_path = s
      .way_back
      .as_ref()
      .map(|w| self.way_back_dir().join(&w.name));
    let from = match &s.phase {
      super::machine::Phase::Watching { from, .. } => Some(from.clone()),
      _ => None,
    };
    let list_allows = from
      .as_deref()
      .is_none_or(|f| self.back_allowed_now(feed, &s, f, now));
    // Recovery reads both file records again from the verified list.
    // The saved state alone cannot authorize an exchange.
    let linux_files = (|| {
      let platform = self.platform.filter(|p| *p == Platform::LinuxX64)?;
      let feed = feed?;
      let previous = from.as_deref()?;
      let file =
        |version: &str| platform.pick(feed.releases.iter().find(|r| r.version == version)?);
      let old = file(previous)?;
      let new = file(&self.running)?;
      if !s.way_back.as_ref()?.is(previous, old)
        || !matches!(&s.phase,
         super::machine::Phase::Watching {sha256, ..} if sha256 == &new.sha256)
      {
        return None;
      }
      Some((
        updater_6529::Artifact {
          size: new.size,
          sha256: &new.sha256,
        },
        updater_6529::Artifact {
          size: old.size,
          sha256: &old.sha256,
        },
      ))
    })();
    let signed = self.check.running_build().is_ok();
    let at_hand = signed
      && match self.platform {
        Some(Platform::WindowsX64) => s.way_back.as_ref().is_some_and(|w| {
          let p = self.way_back_dir().join(&w.name);
          still_matches(&p, w.size, &w.sha256) && self.check.installer(&p).is_ok()
        }),
        Some(Platform::MacArm64 | Platform::MacX64 | Platform::LinuxX64) => from
          .as_deref()
          .is_some_and(|f| self.apply.way_back_at_hand(None, f, linux_files)),
        None => false,
      };
    let was_going_back = matches!(s.phase, super::machine::Phase::GoingBack { .. });
    let start = s.on_start_with(&self.running, now, at_hand, list_allows);
    self.write(&s)?;
    // A way back that ended (went back, or failed to): the downloaded
    // installers of the refused release and of the way back are no longer
    // needed (rehearsal: 168 MB stayed until the next good update).
    if was_going_back {
      let _ = std::fs::remove_dir_all(self.way_back_dir());
      sweep(&self.staging(), &[]);
    }
    match start {
      Start::GoBack { to } => {
        let installer = match self.platform {
          Some(Platform::WindowsX64) => wb_path.as_deref(),
          _ => None,
        };
        match self.apply.go_back(installer, &to, linux_files) {
          Ok(()) => Ok(true),
          Err(e) => {
            s.go_back_failed(now, &e);
            self.write(&s)?;
            Err(e)
          }
        }
      }
      _ => Ok(false),
    }
  }

  /// Removes a kept way back that nothing needs any more: no install under
  /// way and none ready. The start that ends a way back tries this too,
  /// but on Windows the way back's installer is still finishing then (it
  /// started this app with `/R`) and its file can't be removed yet (seen
  /// in the rc3 rehearsal: 87 MB stayed in `way-back/`).
  pub fn tidy(&self) {
    let _g = STATE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let s = self.load();
    if s.phase == super::machine::Phase::Idle && s.ready.is_none() && s.way_back.is_none() {
      let _ = std::fs::remove_dir_all(self.way_back_dir());
    }
  }

  pub fn web_ready(&self, now: u64) {
    let _ = self.edit(|s| s.web_ready(&self.running, now));
  }

  /// True when the probation passed now.
  pub fn healthy(&self, now: u64, clean_quit: bool) -> bool {
    let outcome = self.edit(|s| {
      let recovery = match (&s.phase, &s.way_back) {
        (super::machine::Phase::Watching { sha256, .. }, Some(previous))
          if self.platform == Some(Platform::LinuxX64) =>
        {
          Some((sha256.clone(), previous.clone()))
        }
        _ => None,
      };
      (s.healthy(&self.running, now, clean_quit), recovery)
    });
    let Ok((passed, recovery)) = outcome else {
      return false;
    };
    if passed {
      if let Some((digest, previous)) = recovery {
        if let Err(e) = self.apply.confirmed(&digest, &previous) {
          (self.log)(&format!("Could not retire the previous AppImage ({e})"));
        }
      }
      let _ = std::fs::remove_dir_all(self.way_back_dir());
      sweep(&self.staging(), &[]);
    }
    passed
  }

  /// The two switches, changed at once and logged.
  pub fn set_switches(&self, check: Option<bool>, auto: Option<bool>) -> Result<(), String> {
    self.edit(|s| {
      if let Some(c) = check {
        s.check = c;
      }
      if let Some(a) = auto {
        s.auto = a;
      }
    })?;
    (self.log)(&format!(
      "settings changed by the page: check {check:?}, install automatically {auto:?}"
    ));
    Ok(())
  }
}

impl Updater<'_> {
  /// What the page's state needs from a held list (`feed`) and the last
  /// check, for status::state.
  pub fn facts(
    &self,
    feed: Option<&Feed>,
    checked: Option<Result<(), crate::updates::Error>>,
    checked_at: Option<u64>,
    downloading: Option<(u64, u64)>,
    now: u64,
  ) -> super::status::Facts {
    use crate::updates::version::Version;
    let mut f = super::status::Facts {
      running: self.running.clone(),
      checked,
      checked_at,
      downloading,
      ..Default::default()
    };
    let Some(feed) = feed else {
      return f;
    };
    let me = policy::own_on(feed, &self.running, self.channel);
    let cur = Version::parse(&me.current).ok();
    use crate::updates::check::{assess_with, Verdict};
    match assess_with(feed, &self.running, self.channel, now, self.platform) {
      Ok(Verdict::Available { release, .. }) => {
        f.newer = Some((release.version.clone(), release.is_urgent()));
        f.notes = Some(release.notes);
        f.notes_url = release
          .notes_url
          .filter(|u| crate::updates::feed::https(u) && !u.contains(char::is_whitespace));
      }
      Ok(Verdict::Current { .. }) => {}
      Err(err) => f.checked = Some(Err(err)),
    }
    f.unsafe_reason = feed
      .unsafe_versions
      .iter()
      .find(|u| policy::same(&u.version, &self.running))
      .map(|u| u.reason.clone());
    let below_min = feed
      .min_supported
      .as_deref()
      .and_then(|m| Version::parse(m).ok())
      .zip(cur)
      .is_some_and(|(m, c)| c < m);
    f.below_min = below_min;
    if below_min {
      f.deadline = feed
        .deadline
        .as_deref()
        .and_then(crate::updates::time::parse_utc);
    }
    if f.newer.is_some() {
      f.cannot_install = self
        .check
        .running_build()
        .err()
        .or_else(|| self.apply.can_install().err())
        .or_else(|| {
          if self.platform.is_none() {
            return Some("Download this update manually".into());
          }
          let s = self.load();
          let p = self.plan(feed, now).ok()?;
          let r = s.ready.as_ref()?;
          if !r.is(&p.version, &p.file)
            || !still_matches(&self.staging().join(&r.name), r.size, &r.sha256)
          {
            return Some("The downloaded update needs to be checked again".into());
          }
          self.verify_recovery(&p, &s).err()
        });
    }
    f
  }
}
