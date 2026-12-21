// OWNER: auto-update
//
// The operating system's check of a downloaded installer, after its size
// and SHA-256 matched the signed list, as defence in depth (the validator's
// `check_file` / `check_app`, release/0.1.0-rc.21). The list's SHA-256 over
// the whole file stays the primary control: it also covers bytes appended
// after an Authenticode signature, which WinVerifyTrust does not (unless
// the computer opted into `EnableCertPaddingCheck`).
//
// - Windows: `WinVerifyTrust` must trust the file's Authenticode signature
//   (intact, chained to a trusted root, valid or timestamped), with
//   revocation checked over the whole chain; a revocation server that can't
//   be reached does not block (soft fail), a revoked certificate does. The
//   leaf certificate must name `SIGNER` ("6529 Collection LLC") and carry
//   the compiled-in subject fields (`SUBJECT`: organisation, country,
//   registration number, jurisdiction, business category), and so must the
//   running program's own: an unsigned or differently signed build (a local
//   or development build) installs nothing. The issuer and the key are not
//   pinned (a renewal or a CA change keeps working). Revocation checking is
//   Desktop's own addition (the validator asks none).
// - macOS: one code requirement compiled in (`APP_REQUIREMENT`): Apple's
//   anchor, a Developer ID certificate of team `TEAM_ID`, and for the app
//   the bundle ID `io.6529.desktop`. The disk image: `codesign --verify`
//   with the team requirement, and Gatekeeper's notarization assessment.
//   The app inside it (after it is mounted): `codesign --verify --deep
//   --strict -R=<requirement>`, `spctl -a -t exec`, and its version equal
//   to the list's. The running app must meet the same requirement.
//
// The checks run programs only on macOS (`/usr/bin/codesign`,
// `/usr/sbin/spctl`, absolute paths); Windows uses the API in-process.

use std::path::Path;
#[cfg(any(windows, target_os = "macos"))]
use std::sync::OnceLock;

/// The name on 6529's Authenticode signature (the validator's `SIGNER`).
pub const SIGNER: &str = "6529 Collection LLC";
/// The production bundle ID (tauri.production.conf.json).
pub const BUNDLE_ID: &str = "io.6529.desktop";
/// 6529 Collection LLC's Apple Developer ID team (the notarized 0.1.0-rc.1
/// and rc.2 disk images).
pub const TEAM_ID: &str = "4962266Y3D";

/// Checks a downloaded installer before anything of it runs.
pub trait FileCheck: Send + Sync {
  /// Ok when the operating system's signature check of `path` passes and
  /// names 6529 (the same certificate subject and issuer as this build).
  fn installer(&self, path: &Path) -> Result<(), String>;
  /// Ok when this running build is itself signed by 6529 (the anchor: a
  /// build that is not installs nothing).
  fn running_build(&self) -> Result<(), String>;
}

/// The real checks of this platform.
pub struct Os;

/// Who signed a Windows program: the leaf certificate's display name, and
/// its subject and issuer in X.500 form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signer {
  pub name: String,
  /// The whole subject, X.500 form (for messages and logs only).
  pub subject: String,
  /// The issuer, X.500 form (for messages and logs only: not compared, so a
  /// renewal by another CA or intermediate keeps working).
  pub issuer: String,
  /// The subject attributes of `SUBJECT`, by OID, as the certificate has
  /// them (missing ones absent).
  pub fields: Vec<(String, String)>,
}

/// The subject fields of 6529's Authenticode certificate, compiled in (read
/// from the signed 0.1.0-rc.2 installer, 2026-11-17): organisation, country,
/// company registration number, jurisdiction state and country, business
/// category (an EV certificate's identity). Every one must be present and
/// equal on the installer and on the running program (the three products'
/// shared rule, 2026-11-17: the subject, never the issuer or the key, so a
/// renewal or a CA change keeps working).
pub const SUBJECT: &[(&str, &str)] = &[
  ("2.5.4.10", "6529 Collection LLC"),
  ("2.5.4.6", "US"),
  ("2.5.4.5", "6275363"),
  ("1.3.6.1.4.1.311.60.2.1.2", "Delaware"),
  ("1.3.6.1.4.1.311.60.2.1.3", "US"),
  ("2.5.4.15", "Private Organization"),
];

/// Every `SUBJECT` field present and equal in `got`.
pub fn subject_is_6529(got: &Signer) -> Result<(), String> {
  for (oid, want) in SUBJECT {
    let have = got
      .fields
      .iter()
      .find(|(o, _)| o == oid)
      .map(|(_, v)| v.as_str());
    if have != Some(*want) {
      return Err(format!(
        "its certificate subject lacks {oid}={want:?} (it has {have:?}; subject {})",
        got.subject
      ));
    }
  }
  Ok(())
}

/// The running program's own signer, read once per process (it can't
/// change while the program runs).
#[cfg(windows)]
fn own_signer() -> &'static Result<Signer, String> {
  static OWN: OnceLock<Result<Signer, String>> = OnceLock::new();
  OWN.get_or_init(|| {
    let exe = std::env::current_exe().map_err(|e| format!("this program's path ({e})"))?;
    // The messages name "the installer"; here it is this program.
    let s = windows::authenticode(&exe).map_err(|e| e.replace("the installer", "it"))?;
    if s.name != SIGNER {
      return Err(format!("it is signed by {:?}, not {SIGNER:?}", s.name));
    }
    subject_is_6529(&s)?;
    Ok(s)
  })
}

#[cfg(target_os = "macos")]
fn own_ok() -> &'static Result<(), String> {
  static OWN: OnceLock<Result<(), String>> = OnceLock::new();
  OWN.get_or_init(|| {
    let exe = std::env::current_exe().map_err(|e| format!("this program's path ({e})"))?;
    macos::running_app(&exe)
  })
}

impl FileCheck for Os {
  fn installer(&self, path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
      let own = own_signer()
        .as_ref()
        .map_err(|e| format!("this build is not 6529's signed release: {e}"))?;
      same_signer(windows::authenticode(path), own)
    }
    #[cfg(target_os = "macos")]
    {
      macos::dmg(path)
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
      updater_6529::appimage::download(path)
        .map(|_| ())
        .map_err(|e| e.to_string())
    }
    #[cfg(not(any(
      windows,
      target_os = "macos",
      all(target_os = "linux", target_arch = "x86_64")
    )))]
    {
      let _ = path;
      Err("this system has no automatic updates".into())
    }
  }

  fn running_build(&self) -> Result<(), String> {
    #[cfg(windows)]
    {
      own_signer()
        .as_ref()
        .map(|_| ())
        .map_err(|e| format!("this build is not 6529's signed release: {e}"))
    }
    #[cfg(target_os = "macos")]
    {
      own_ok().clone()
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
      super::linux::running().map(|_| ())
    }
    #[cfg(not(any(
      windows,
      target_os = "macos",
      all(target_os = "linux", target_arch = "x86_64")
    )))]
    {
      Err("this system has no automatic updates".into())
    }
  }
}

/// The signer name check alone (the validator's rule).
pub fn signed_by_6529(signer: Result<String, String>) -> Result<(), String> {
  match signer {
    Ok(name) if name == SIGNER => Ok(()),
    Ok(name) => Err(format!("it is signed by {name:?}, not {SIGNER:?}")),
    Err(e) => Err(e),
  }
}

/// Desktop's rule: the name is 6529's, and the compiled-in subject fields
/// are on the installer and on the running program (`own`).
pub fn same_signer(got: Result<Signer, String>, own: &Signer) -> Result<(), String> {
  let got = got?;
  signed_by_6529(Ok(got.name.clone()))?;
  subject_is_6529(own).map_err(|e| format!("this build: {e}"))?;
  subject_is_6529(&got)
}

/// A tool's message without this computer's paths (the macOS rehearsal:
/// codesign and spctl name the file they refuse, under the user's home,
/// and the page shows the message): each of `files` becomes its own name
/// (a file inside it keeps its path below that name) and the home folder
/// becomes `~`.
#[cfg(any(target_os = "macos", test))]
pub fn without_paths(text: &str, files: &[&Path], home: Option<&Path>) -> String {
  let mut out = text.to_string();
  for f in files {
    let full = f.to_string_lossy();
    if full.is_empty() {
      continue;
    }
    if let Some(name) = f.file_name() {
      out = out.replace(full.as_ref(), &name.to_string_lossy());
    }
  }
  if let Some(h) = home {
    let h = h.to_string_lossy();
    if h.len() > 1 {
      out = out.replace(h.as_ref(), "~");
    }
  }
  out
}

#[cfg(windows)]
pub mod windows {
  use super::Signer;
  use std::path::Path;
  use std::ptr::{null, null_mut};

  fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.encode_wide().chain(std::iter::once(0)).collect()
  }

  const TRUST_E_NOSIGNATURE: i32 = 0x800B0100_u32 as i32;
  const TRUST_E_SUBJECT_FORM_UNKNOWN: i32 = 0x800B0003_u32 as i32;
  const TRUST_E_PROVIDER_UNKNOWN: i32 = 0x800B0001_u32 as i32;
  const CERT_E_REVOKED: i32 = 0x800B010C_u32 as i32;
  const CRYPT_E_REVOKED: i32 = 0x80092010_u32 as i32;
  const CRYPT_E_NO_REVOCATION_CHECK: i32 = 0x80092012_u32 as i32;
  const CRYPT_E_REVOCATION_OFFLINE: i32 = 0x80092013_u32 as i32;

  /// The name on `path`'s Authenticode signature when Windows trusts it
  /// (the validator's `authenticode_signer`; revocation not asked).
  pub fn authenticode_signer(path: &Path) -> Result<String, String> {
    verify(path, false).map(|s| s.name).map_err(String::from)
  }

  /// Who signed `path`, when Windows trusts the signature with revocation
  /// checked over the whole chain. A revocation answer that can't be had
  /// (offline, no check possible) is retried without revocation (soft
  /// fail); a revoked certificate is refused.
  pub fn authenticode(path: &Path) -> Result<Signer, String> {
    match verify(path, true) {
      Err(Code(rc)) if rc == CRYPT_E_REVOCATION_OFFLINE || rc == CRYPT_E_NO_REVOCATION_CHECK => {
        verify(path, false).map_err(String::from)
      }
      other => other.map_err(String::from),
    }
  }

  /// A failure, with Windows' code when it gave one.
  pub struct Code(pub i32);

  impl From<Code> for String {
    fn from(Code(rc): Code) -> String {
      match rc {
        TRUST_E_NOSIGNATURE | TRUST_E_SUBJECT_FORM_UNKNOWN | TRUST_E_PROVIDER_UNKNOWN => {
          "the installer has no signature".into()
        }
        CERT_E_REVOKED | CRYPT_E_REVOKED => "its signing certificate is revoked".into(),
        0 => "Windows couldn't read who signed the installer".into(),
        rc => format!(
          "Windows doesn't trust the installer's signature (0x{:08X})",
          rc as u32
        ),
      }
    }
  }

  fn verify(path: &Path, revocation: bool) -> Result<Signer, Code> {
    use windows_sys::Win32::Security::Cryptography::{
      CertGetNameStringW, CertNameToStrW, CERT_NAME_ATTR_TYPE, CERT_NAME_SIMPLE_DISPLAY_TYPE,
      CERT_X500_NAME_STR, X509_ASN_ENCODING,
    };
    use windows_sys::Win32::Security::WinTrust::{
      WTHelperGetProvCertFromChain, WTHelperGetProvSignerFromChain, WTHelperProvDataFromStateData,
      WinVerifyTrust, WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0,
      WINTRUST_FILE_INFO, WTD_CHOICE_FILE, WTD_REVOCATION_CHECK_CHAIN, WTD_REVOKE_NONE,
      WTD_REVOKE_WHOLECHAIN, WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE,
    };
    let file = wide(path.as_os_str());
    let mut info = WINTRUST_FILE_INFO {
      cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
      pcwszFilePath: file.as_ptr(),
      hFile: null_mut(),
      pgKnownSubject: null_mut(),
    };
    let mut data = WINTRUST_DATA {
      cbStruct: size_of::<WINTRUST_DATA>() as u32,
      dwUIChoice: WTD_UI_NONE,
      fdwRevocationChecks: if revocation {
        WTD_REVOKE_WHOLECHAIN
      } else {
        WTD_REVOKE_NONE
      },
      dwUnionChoice: WTD_CHOICE_FILE,
      Anonymous: WINTRUST_DATA_0 { pFile: &mut info },
      dwStateAction: WTD_STATEACTION_VERIFY,
      dwProvFlags: if revocation {
        WTD_REVOCATION_CHECK_CHAIN
      } else {
        0
      },
      ..WINTRUST_DATA::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    // SAFETY: the structures above live until the close below; WinVerifyTrust
    // keeps its state in data.hWVTStateData until then.
    let rc = unsafe { WinVerifyTrust(null_mut(), &mut action, (&raw mut data).cast()) };
    let signer = if rc == 0 {
      // SAFETY: the state WinVerifyTrust returned, read before it is closed;
      // each pointer is checked before it is followed.
      unsafe {
        let prov = WTHelperProvDataFromStateData(data.hWVTStateData);
        let sgnr = if prov.is_null() {
          null_mut()
        } else {
          WTHelperGetProvSignerFromChain(prov, 0, 0, 0)
        };
        let cert = if sgnr.is_null() {
          null_mut()
        } else {
          WTHelperGetProvCertFromChain(sgnr, 0)
        };
        if cert.is_null() || (*cert).pCert.is_null() || (*(*cert).pCert).pCertInfo.is_null() {
          None
        } else {
          let ctx = (*cert).pCert;
          let mut buf = [0u16; 512];
          let n = CertGetNameStringW(
            ctx,
            CERT_NAME_SIMPLE_DISPLAY_TYPE,
            0,
            null(),
            buf.as_mut_ptr(),
            buf.len() as u32,
          );
          let name = (n > 1).then(|| String::from_utf16_lossy(&buf[..(n as usize - 1)]));
          let x500 =
            |blob: *const windows_sys::Win32::Security::Cryptography::CRYPT_INTEGER_BLOB| {
              let mut b = [0u16; 1024];
              let n = CertNameToStrW(
                X509_ASN_ENCODING,
                blob,
                CERT_X500_NAME_STR,
                b.as_mut_ptr(),
                b.len() as u32,
              );
              (n > 1).then(|| String::from_utf16_lossy(&b[..(n as usize - 1)]))
            };
          let info = (*ctx).pCertInfo;
          // Each compiled-in subject attribute, by its OID.
          let mut fields = Vec::new();
          for (oid, _) in super::SUBJECT {
            let oid_c: Vec<u8> = oid.bytes().chain(std::iter::once(0)).collect();
            let mut b = [0u16; 512];
            let n = CertGetNameStringW(
              ctx,
              CERT_NAME_ATTR_TYPE,
              0,
              oid_c.as_ptr().cast(),
              b.as_mut_ptr(),
              b.len() as u32,
            );
            if n > 1 {
              fields.push((
                oid.to_string(),
                String::from_utf16_lossy(&b[..(n as usize - 1)]),
              ));
            }
          }
          match (
            name,
            x500(&raw const (*info).Subject),
            x500(&raw const (*info).Issuer),
          ) {
            (Some(name), Some(subject), Some(issuer)) => Some(Signer {
              name,
              subject,
              issuer,
              fields,
            }),
            _ => None,
          }
        }
      }
    } else {
      None
    };
    data.dwStateAction = WTD_STATEACTION_CLOSE;
    // SAFETY: closes the state the verify above opened.
    unsafe { WinVerifyTrust(null_mut(), &mut action, (&raw mut data).cast()) };
    match (rc, signer) {
      (0, Some(s)) => Ok(s),
      (rc, _) => Err(Code(rc)),
    }
  }
}

/// macOS pads missing minor and patch components with zero. Refuse invalid
/// values so the previous app stays in place if the comparison cannot run.
#[cfg(any(test, target_os = "macos"))]
pub(super) fn check_macos_version(installed: &str, required: &str) -> Result<(), String> {
  fn version(text: &str) -> Option<[u32; 3]> {
    let mut fields = [0; 3];
    for (index, field) in text.split('.').enumerate() {
      if !field.bytes().all(|b| b.is_ascii_digit()) {
        return None;
      }
      *fields.get_mut(index)? = field.parse().ok()?;
    }
    (fields[0] > 0).then_some(fields)
  }

  let running = version(installed).ok_or("cannot read this Mac's system version")?;
  let minimum = version(required).ok_or("cannot read the update's minimum macOS version")?;
  if running < minimum {
    return Err(format!(
      "this update needs macOS {required} or later. This Mac runs {installed}."
    ));
  }
  Ok(())
}

#[cfg(target_os = "macos")]
pub mod macos {
  use super::{BUNDLE_ID, TEAM_ID};
  use std::path::{Path, PathBuf};
  use std::process::{Command, Stdio};

  /// A Developer ID certificate of 6529's team, under Apple's anchor.
  pub fn team_requirement() -> String {
    format!(
      "anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = \"{TEAM_ID}\""
    )
  }

  /// The app's requirement: the team's, and the bundle ID.
  pub fn app_requirement() -> String {
    format!("identifier \"{BUNDLE_ID}\" and {}", team_requirement())
  }

  fn run(program: &str, args: &[&std::ffi::OsStr]) -> Result<std::process::Output, String> {
    Command::new(program)
      .args(args)
      .stdin(Stdio::null())
      .output()
      .map_err(|e| format!("{program} couldn't run ({e})"))
  }

  /// The tool's answer for `file`: its message without local paths.
  fn ok(o: std::process::Output, what: &str, file: &Path) -> Result<(), String> {
    if o.status.success() {
      Ok(())
    } else {
      let home = std::env::var_os("HOME").map(PathBuf::from);
      let said = super::without_paths(
        String::from_utf8_lossy(&o.stderr).trim(),
        &[file],
        home.as_deref(),
      );
      Err(format!("{what} ({said})"))
    }
  }

  /// The disk image: signed by 6529's team, and notarized.
  pub fn dmg(dmg: &Path) -> Result<(), String> {
    let req = format!("-R={}", team_requirement());
    ok(
      run(
        "/usr/bin/codesign",
        &["--verify".as_ref(), req.as_ref(), dmg.as_os_str()],
      )?,
      "the disk image is not signed by 6529's Developer ID",
      dmg,
    )?;
    ok(
      run(
        "/usr/sbin/spctl",
        &[
          "-a".as_ref(),
          "-t".as_ref(),
          "open".as_ref(),
          "--context".as_ref(),
          "context:primary-signature".as_ref(),
          dmg.as_os_str(),
        ],
      )?,
      "Gatekeeper refuses the disk image",
      dmg,
    )
  }

  /// The .app bundle that holds `exe`.
  pub fn bundle_of(exe: &Path) -> Option<PathBuf> {
    exe
      .ancestors()
      .find(|p| p.extension().is_some_and(|e| e == "app"))
      .map(Path::to_path_buf)
  }

  /// The running app meets the app requirement (an ad hoc or unsigned
  /// build does not, and installs nothing).
  pub fn running_app(exe: &Path) -> Result<(), String> {
    let bundle = bundle_of(exe).ok_or("this program is not inside an app")?;
    let req = format!("-R={}", app_requirement());
    ok(
      run(
        "/usr/bin/codesign",
        &[
          "--verify".as_ref(),
          "--deep".as_ref(),
          "--strict".as_ref(),
          req.as_ref(),
          bundle.as_os_str(),
        ],
      )?,
      "this app is not 6529's signed release",
      &bundle,
    )
  }

  /// The checks of a new app before it is installed: one codesign run with
  /// the compiled-in requirement, Gatekeeper's execution assessment, and
  /// its version.
  pub fn check_app(app: &Path, version: &str) -> Result<(), String> {
    let req = format!("-R={}", app_requirement());
    ok(
      run(
        "/usr/bin/codesign",
        &[
          "--verify".as_ref(),
          "--deep".as_ref(),
          "--strict".as_ref(),
          req.as_ref(),
          app.as_os_str(),
        ],
      )?,
      "codesign refuses it (not 6529's Developer ID app)",
      app,
    )?;
    ok(
      run(
        "/usr/sbin/spctl",
        &[
          "-a".as_ref(),
          "-t".as_ref(),
          "exec".as_ref(),
          app.as_os_str(),
        ],
      )?,
      "Gatekeeper refuses the app",
      app,
    )?;
    let plist = app.join("Contents").join("Info.plist");
    let p = run(
      "/usr/bin/defaults",
      &[
        "read".as_ref(),
        plist.as_os_str(),
        "CFBundleShortVersionString".as_ref(),
      ],
    )?;
    let got = String::from_utf8_lossy(&p.stdout).trim().to_string();
    if got != version {
      return Err(format!("it is version {got:?}, not {version}"));
    }
    let minimum = run(
      "/usr/bin/plutil",
      &[
        "-extract".as_ref(),
        "LSMinimumSystemVersion".as_ref(),
        "raw".as_ref(),
        "-expect".as_ref(),
        "string".as_ref(),
        plist.as_os_str(),
      ],
    )?;
    let running = run("/usr/bin/sw_vers", &["-productVersion".as_ref()])?;
    if !minimum.status.success() || !running.status.success() {
      return Err("could not check whether this Mac can run the update".into());
    }
    super::check_macos_version(
      String::from_utf8_lossy(&running.stdout).trim(),
      String::from_utf8_lossy(&minimum.stdout).trim(),
    )
  }
}
