// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Offline release signing tool (`br-sign`, not shipped).

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use br_installer::{SETUP_EXE, SETUP_JSON, SetupManifest, append_payload};
use br_integrity::{
    EMERGENCY_JSON, EMERGENCY_PQ_SIG_JSON, EMERGENCY_SIG_JSON, EVAL_OWNER, EmergencyManifest, INTEGRITY_JSON, INTEGRITY_SIG_JSON, Purpose, UPDATE_JSON, UPDATE_PQ_SIG_JSON, UPDATE_SIG_JSON,
    TrustRoot, UpdateManifest, build_manifest, check_dir, is_trust_file_name, load_trust_dir,
};
use br_trust::{
    KeyEntry, KeyStatus, RELEASE_THRESHOLD_V1, ReleasePolicy, RevokeReason, Role, RootSet, SigFile,
    TRUST_FORMAT, TRUST_FORMAT_PQ, TrustFile, add_signature, keyid, sign_bytes, sign_bytes_hybrid,
    verify_chain,
};

mod pq_keys;
use p256::ecdsa::SigningKey;
use p256::pkcs8::{DecodePrivateKey, EncodePrivateKey, EncodePublicKey, LineEnding};
use rand_core::OsRng;
use zip::CompressionMethod;
use zip::write::{SimpleFileOptions, ZipWriter};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(msg) = run(&args) {
        eprintln!("br-sign: {msg}");
        std::process::exit(1);
    }
}

fn run(args: &[String]) -> Result<(), String> {
    let Some(cmd) = args.first().map(String::as_str) else {
        return Err(usage().to_string());
    };
    match cmd {
        "keygen" => cmd_keygen(&args[1..]),
        "pq-keygen" => cmd_pq_keygen(&args[1..]),
        "manifest" => cmd_manifest(&args[1..]),
        "verify" => cmd_verify(&args[1..]),
        "pack" => cmd_pack(&args[1..]),
        "update" => cmd_update(&args[1..]),
        "emergency" => cmd_emergency(&args[1..]),
        "sign-file" => cmd_sign_file(&args[1..]),
        "verify-file" => cmd_verify_file(&args[1..]),
        "trust" => cmd_trust(&args[1..]),
        "key-check" => cmd_key_check(&args[1..]),
        "-h" | "--help" | "help" => {
            println!("{}", usage());
            Ok(())
        }
        other => Err(format!("unknown subcommand '{other}'\n\n{}", usage())),
    }
}

fn usage() -> &'static str {
    "Usage:\n  \
     br-sign keygen [--role root|release] [--encrypt] [--pq] --private <path> --public <path>\n  \
     br-sign pq-keygen [--encrypt] --private <path> --public <path>   (adds the ML-DSA-65 half <path>.mldsa65)\n  \
     br-sign manifest <layout dir> --key <private.pem> --trust <trust dir> --version <v>\n  \
     br-sign manifest <layout dir> --version <v> --unsigned   (writes integrity.json only)\n  \
     br-sign verify <layout dir> --trust <trust dir>\n  \
     br-sign pack --stub <br-installer.exe> --layout <dir> [--trust <trust dir>] --version <v> --out <file>\n  \
     br-sign update --installer <path> --version <v> --key <private.pem> --trust <trust dir> [--classic-trust <dir>] --out <dir>\n  \
     br-sign update --installer <path> --version <v> --out <dir> --unsigned   (writes update.json only)\n  \
     br-sign emergency --update <update.json> --class privacy|data-loss|security|other-critical --reason <text> --since <v> --out <dir>\n  \
     br-sign sign-file <integrity.json|update.json|emergency.json> --kind integrity|update|emergency --key <private.pem> --trust <trust dir> --version <v> [--classic-trust <dir>] [--out <dir>]\n  \
     br-sign verify-file <integrity.json|update.json> --kind integrity|update --trust <trust dir> [--classic-trust <dir>]\n  \
     br-sign trust init [--pq] --root <pub.pem>... --threshold <n> --release <pub.pem> --owner \"<name (@handle)>\" [--channels dev|dev,stable] --expires <RFC3339> --out <dir>\n  \
     br-sign trust init --eval [--pq] --root <pub.pem> --threshold 1 --release <pub.pem> --expires <RFC3339> --out <dir>   (hand-check builds)\n  \
     br-sign trust next --prev <trust-N.json> [--add-release <pub.pem> --owner \"...\" [--channels dev|dev,stable]] [--retire <keyid>] [--revoke <keyid> --reason compromised|lost-possibly-stolen] [--replace-root <old keyid> <new pub.pem>] [--expires <RFC3339>] --out <dir>\n  \
     br-sign trust sign --key <priv.pem> <trust-N.json>\n  \
     br-sign trust verify <dir>
       br-sign key-check --key <private.pem> [--trust <trust dir> [--version <v>]]"
}

const PASSPHRASE_ENV: &str = "BR_SIGN_PASSPHRASE";
const MIN_PASSPHRASE: usize = 12;

fn passphrase_from_env(new_key: bool) -> Result<p256::elliptic_curve::zeroize::Zeroizing<String>, String> {
    let pw = std::env::var(PASSPHRASE_ENV)
        .map_err(|_| format!("set {PASSPHRASE_ENV} to the key passphrase"))?;
    if new_key && pw.chars().count() < MIN_PASSPHRASE {
        return Err(format!("the passphrase needs at least {MIN_PASSPHRASE} characters"));
    }
    Ok(p256::elliptic_curve::zeroize::Zeroizing::new(pw))
}

fn read_private_pem(path: &Path) -> Result<p256::elliptic_curve::zeroize::Zeroizing<String>, String> {
    let raw = p256::elliptic_curve::zeroize::Zeroizing::new(
        fs::read_to_string(path)
            .map_err(|e| format!("reading private key '{}': {e}", path.display()))?,
    );
    if !raw.contains("ENCRYPTED PRIVATE KEY") {
        return Ok(raw);
    }
    let pw = passphrase_from_env(false)?;
    let sk = SigningKey::from_pkcs8_encrypted_pem(raw.trim(), pw.as_bytes())
        .map_err(|_| format!("wrong passphrase or damaged key '{}'", path.display()))?;
    sk.to_pkcs8_pem(LineEnding::LF)
        .map_err(|e| format!("encoding private key PEM: {e}"))
}

fn cmd_keygen(args: &[String]) -> Result<(), String> {
    let mut private_path: Option<PathBuf> = None;
    let mut public_path: Option<PathBuf> = None;
    let mut role = Role::Release;
    let mut encrypt = false;
    let mut pq = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--encrypt" => encrypt = true,
            "--pq" => pq = true,
            "--private" if i + 1 < args.len() => {
                i += 1;
                private_path = Some(PathBuf::from(&args[i]));
            }
            "--public" if i + 1 < args.len() => {
                i += 1;
                public_path = Some(PathBuf::from(&args[i]));
            }
            "--role" if i + 1 < args.len() => {
                i += 1;
                role = match args[i].as_str() {
                    "root" => Role::Root,
                    "release" => Role::Release,
                    other => {
                        return Err(format!(
                            "invalid --role '{other}' (expected 'root' or 'release')"
                        ));
                    }
                };
            }
            other => return Err(format!("unexpected argument '{other}'")),
        }
        i += 1;
    }

    let _ = role;
    let priv_p = private_path.ok_or("keygen requires --private <path>")?;
    let pub_p = public_path.ok_or("keygen requires --public <path>")?;

    if priv_p.exists() {
        return Err(format!(
            "refusing to overwrite existing private key '{}'",
            priv_p.display()
        ));
    }
    if pub_p.exists() {
        return Err(format!(
            "refusing to overwrite existing public key '{}'",
            pub_p.display()
        ));
    }

    let passphrase = if encrypt {
        Some(passphrase_from_env(true)?)
    } else {
        None
    };
    let signing_key = SigningKey::random(&mut OsRng);
    let verifying_key = signing_key.verifying_key();

    let priv_pem = match passphrase {
        Some(ref pw) => signing_key
            .to_pkcs8_encrypted_pem(&mut OsRng, pw.as_bytes(), LineEnding::LF)
            .map_err(|e| format!("encrypting private key PEM: {e}"))?,
        None => signing_key
            .to_pkcs8_pem(LineEnding::LF)
            .map_err(|e| format!("encoding private key PEM: {e}"))?,
    };
    let pub_pem = verifying_key
        .to_public_key_pem(LineEnding::LF)
        .map_err(|e| format!("encoding public key PEM: {e}"))?;
    let fp = keyid(&pub_pem).map_err(|e| format!("computing key fingerprint: {e}"))?;

    for p in [pq_keys::pq_path(&priv_p), pq_keys::pq_path(&pub_p)] {
        if pq && p.exists() {
            return Err(format!("refusing to overwrite existing ML-DSA key '{}'", p.display()));
        }
    }
    write_new_file(&priv_p, priv_pem.as_bytes())?;
    write_new_file(&pub_p, pub_pem.as_bytes())?;
    if pq {
        pq_keys::generate(&priv_p, &pub_p, passphrase.as_ref().map(|p| p.as_str()))?;
    }

    println!("{fp}");
    Ok(())
}

fn cmd_pq_keygen(args: &[String]) -> Result<(), String> {
    let mut private_path: Option<PathBuf> = None;
    let mut public_path: Option<PathBuf> = None;
    let mut encrypt = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--encrypt" => encrypt = true,
            "--private" if i + 1 < args.len() => {
                i += 1;
                private_path = Some(PathBuf::from(&args[i]));
            }
            "--public" if i + 1 < args.len() => {
                i += 1;
                public_path = Some(PathBuf::from(&args[i]));
            }
            other => return Err(format!("unexpected argument '{other}'")),
        }
        i += 1;
    }
    let priv_p = private_path.ok_or("pq-keygen requires --private <path>")?;
    let pub_p = public_path.ok_or("pq-keygen requires --public <path>")?;
    let pem = read_private_pem(&priv_p)?;
    let sk = SigningKey::from_pkcs8_pem(pem.trim())
        .map_err(|e| format!("invalid private key PEM: {e}"))?;
    let pub_pem = read_pub_pem(&pub_p)?;
    let paired = sk
        .verifying_key()
        .to_public_key_pem(LineEnding::LF)
        .map_err(|e| format!("encoding public key PEM: {e}"))?;
    if keyid(&paired).ok() != keyid(&pub_pem).ok() {
        return Err(format!(
            "'{}' is not the public key of '{}'",
            pub_p.display(),
            priv_p.display()
        ));
    }
    let passphrase = if encrypt { Some(passphrase_from_env(true)?) } else { None };
    pq_keys::generate(&priv_p, &pub_p, passphrase.as_ref().map(|p| p.as_str()))?;
    println!("{}", keyid(&pub_pem).map_err(|e| format!("computing key fingerprint: {e}"))?);
    Ok(())
}

fn pq_seed(key_path: &Path) -> Result<Option<p256::elliptic_curve::zeroize::Zeroizing<[u8; 32]>>, String> {
    let pw = std::env::var(PASSPHRASE_ENV).ok().map(p256::elliptic_curve::zeroize::Zeroizing::new);
    pq_keys::read_seed(key_path, pw.as_ref().map(|p| p.as_str()))
}

fn sign_entry(bytes: &[u8], priv_pem: &str, key_path: &Path, pq: bool) -> Result<br_trust::SigEntry, String> {
    if !pq {
        return sign_bytes(bytes, priv_pem).map_err(|e| format!("signing: {e}"));
    }
    let seed = pq_seed(key_path)?.ok_or_else(|| {
        format!(
            "'{}' has no ML-DSA-65 half ({}); run br-sign pq-keygen first",
            key_path.display(),
            pq_keys::pq_path(key_path).display()
        )
    })?;
    sign_bytes_hybrid(bytes, priv_pem, &seed).map_err(|e| format!("signing: {e}"))
}

fn release_sig_bytes(bytes: &[u8], priv_pem: &str, key_path: &Path, pq: bool) -> Result<Vec<u8>, String> {
    let mut sig = SigFile::default();
    add_signature(&mut sig, sign_entry(bytes, priv_pem, key_path, pq)?);
    sig.to_canonical_bytes().map_err(|e| format!("serializing signature: {e}"))
}

fn trust_dir_is_pq(dir: &Path) -> Result<bool, String> {
    load_trust_dir(dir, SystemTime::now())
        .map(|t| t.trust.format == TRUST_FORMAT_PQ)
        .map_err(|e| format!("verifying trust dir '{}': {e}", dir.display()))
}

fn pq_public_for(p: &Path, pq: bool) -> Result<Option<String>, String> {
    if !pq {
        return Ok(None);
    }
    pq_keys::read_public(p)?.map(Some).ok_or_else(|| {
        format!(
            "'{}' has no ML-DSA-65 half ({}); run br-sign pq-keygen first",
            p.display(),
            pq_keys::pq_path(p).display()
        )
    })
}

fn cmd_trust(args: &[String]) -> Result<(), String> {
    let Some(sub) = args.first().map(String::as_str) else {
        return Err(format!("trust requires a subcommand\n\n{}", usage()));
    };
    match sub {
        "init" => cmd_trust_init(&args[1..]),
        "next" => cmd_trust_next(&args[1..]),
        "sign" => cmd_trust_sign(&args[1..]),
        "verify" => cmd_trust_verify(&args[1..]),
        "-h" | "--help" | "help" => {
            println!("{}", usage());
            Ok(())
        }
        other => Err(format!(
            "unknown trust subcommand '{other}'\n\n{}",
            usage()
        )),
    }
}

const EVAL_TRUST_FILE: &str = r".betterrecall-eval\trust\trust-1.json";

fn eval_key_ids() -> Result<BTreeSet<String>, String> {
    let Some(profile) = std::env::var_os("USERPROFILE") else {
        return Ok(BTreeSet::new());
    };
    let path = Path::new(&profile).join(EVAL_TRUST_FILE);
    match fs::read(&path) {
        Ok(bytes) => TrustFile::from_bytes(&bytes)
            .map(|t| t.keys.into_keys().collect())
            .map_err(|e| format!("reading the evaluation trust file '{}': {e}", path.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(BTreeSet::new()),
        Err(e) => Err(format!("reading the evaluation trust file '{}': {e}", path.display())),
    }
}

fn refuse_eval_keys(trust: &TrustFile) -> Result<(), String> {
    let eval_ids = eval_key_ids()?;
    for (id, entry) in &trust.keys {
        if entry.owner.as_deref().is_some_and(|o| o.to_lowercase().contains("evaluation build")) {
            return Err(format!("the owner name \"{EVAL_OWNER}\" is reserved for hand-check builds"));
        }
        if eval_ids.contains(id) {
            return Err(format!("key {id} is the evaluation key; it cannot be in a release trust chain"));
        }
    }
    Ok(())
}

fn trust_dir_is_eval(dir: &Path) -> Result<bool, String> {
    TrustRoot::from_dir(dir)
        .map(|r| r.is_eval())
        .map_err(|e| format!("reading '{}': {e}", dir.display()))
}

fn cmd_trust_init(args: &[String]) -> Result<(), String> {
    let mut root_paths: Vec<PathBuf> = Vec::new();
    let mut threshold: Option<u32> = None;
    let mut release_path: Option<PathBuf> = None;
    let mut owner: Option<String> = None;
    let mut channels: Option<Vec<String>> = None;
    let mut expires: Option<String> = None;
    let mut out_dir: Option<PathBuf> = None;
    let mut pq = false;
    let mut eval = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--pq" => pq = true,
            "--eval" => eval = true,
            "--root" if i + 1 < args.len() => {
                i += 1;
                root_paths.push(PathBuf::from(&args[i]));
            }
            "--threshold" if i + 1 < args.len() => {
                i += 1;
                let n: u32 = args[i]
                    .parse()
                    .map_err(|_| format!("invalid --threshold '{}'", args[i]))?;
                threshold = Some(n);
            }
            "--release" if i + 1 < args.len() => {
                i += 1;
                release_path = Some(PathBuf::from(&args[i]));
            }
            "--owner" if i + 1 < args.len() => {
                i += 1;
                owner = Some(args[i].clone());
            }
            "--channels" if i + 1 < args.len() => {
                i += 1;
                channels = Some(parse_channels_arg(&args[i])?);
            }
            "--expires" if i + 1 < args.len() => {
                i += 1;
                expires = Some(args[i].clone());
            }
            "--out" if i + 1 < args.len() => {
                i += 1;
                out_dir = Some(PathBuf::from(&args[i]));
            }
            other => return Err(format!("unexpected argument '{other}'")),
        }
        i += 1;
    }

    if root_paths.is_empty() {
        return Err("trust init requires at least one --root <pub.pem>".to_string());
    }
    let threshold = threshold.ok_or("trust init requires --threshold <n>")?;
    let rel_p = release_path.ok_or("trust init requires --release <pub.pem>")?;
    if eval {
        if owner.is_some() {
            return Err("--eval sets the owner name itself; drop --owner".to_string());
        }
        owner = Some(EVAL_OWNER.to_string());
    }
    let owner = owner.ok_or("trust init requires --owner \"<name (@handle)>\"")?;
    let expires = expires.ok_or("trust init requires --expires <RFC3339>")?;
    let out = out_dir.ok_or("trust init requires --out <dir>")?;

    let mut keys = BTreeMap::new();
    let mut root_ids = Vec::with_capacity(root_paths.len());
    for rp in &root_paths {
        let pem = read_pub_pem(rp)?;
        let id = keyid(&pem).map_err(|e| format!("reading root key '{}': {e}", rp.display()))?;
        if keys.contains_key(&id) {
            return Err(format!("duplicate root key '{}'", rp.display()));
        }
        root_ids.push(id.clone());
        let mut entry = root_key_entry(pem);
        entry.mldsa65 = pq_public_for(rp, pq)?;
        keys.insert(id, entry);
    }

    let rel_pem = read_pub_pem(&rel_p)?;
    let rel_id =
        keyid(&rel_pem).map_err(|e| format!("reading release key '{}': {e}", rel_p.display()))?;
    if keys.contains_key(&rel_id) {
        return Err("release key must not reuse a root key".to_string());
    }
    keys.insert(
        rel_id,
        KeyEntry {
            role: Role::Release,
            public: rel_pem,
            status: Some(KeyStatus::Active),
            since: Some(1),
            retired: None,
            revoked: None,
            reason: None,
            owner: Some(owner),
            added: Some(1),
            channels,
            mldsa65: pq_public_for(&rel_p, pq)?,
        },
    );

    let trust = TrustFile {
        format: if pq { TRUST_FORMAT_PQ } else { TRUST_FORMAT },
        version: 1,
        expires,
        root: RootSet {
            threshold,
            keys: root_ids,
        },
        release: ReleasePolicy {
            threshold: RELEASE_THRESHOLD_V1,
        },
        keys,
    };
    if !eval {
        refuse_eval_keys(&trust)?;
    }

    let trust_bytes = trust
        .to_canonical_bytes()
        .map_err(|e| format!("invalid trust-1.json: {e}"))?;
    let trust_path = out.join("trust-1.json");
    let sig_path = out.join("trust-1.sig.json");

    write_new_file(&trust_path, &trust_bytes)?;
    if !sig_path.exists() {
        let empty_sig = SigFile::default()
            .to_canonical_bytes()
            .map_err(|e| format!("serializing empty signature file: {e}"))?;
        write_new_file(&sig_path, &empty_sig)?;
    }

    println!("wrote {}", trust_path.display());
    Ok(())
}

struct PendingAddRelease {
    pub_path: PathBuf,
    owner: Option<String>,
    channels: Option<Vec<String>>,
}

struct PendingRevoke {
    keyid: String,
    reason: Option<RevokeReason>,
}

fn cmd_trust_next(args: &[String]) -> Result<(), String> {
    let mut prev_path: Option<PathBuf> = None;
    let mut out_dir: Option<PathBuf> = None;
    let mut expires: Option<String> = None;
    let mut adds: Vec<PendingAddRelease> = Vec::new();
    let mut pending_owner: Option<String> = None;
    let mut pending_channels: Option<Vec<String>> = None;
    let mut retires: Vec<String> = Vec::new();
    let mut revokes: Vec<PendingRevoke> = Vec::new();
    let mut pending_reason: Option<RevokeReason> = None;
    let mut replace_roots: Vec<(String, PathBuf)> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--prev" if i + 1 < args.len() => {
                i += 1;
                prev_path = Some(PathBuf::from(&args[i]));
            }
            "--add-release" if i + 1 < args.len() => {
                i += 1;
                adds.push(PendingAddRelease {
                    pub_path: PathBuf::from(&args[i]),
                    owner: pending_owner.take(),
                    channels: pending_channels.take(),
                });
            }
            "--owner" if i + 1 < args.len() => {
                i += 1;
                if let Some(last) = adds.last_mut()
                    && last.owner.is_none()
                {
                    last.owner = Some(args[i].clone());
                } else if pending_owner.is_none() {
                    pending_owner = Some(args[i].clone());
                } else {
                    return Err("--owner specified without a matching --add-release".to_string());
                }
            }
            "--channels" if i + 1 < args.len() => {
                i += 1;
                let parsed = parse_channels_arg(&args[i])?;
                if let Some(last) = adds.last_mut()
                    && last.channels.is_none()
                {
                    last.channels = Some(parsed);
                } else if pending_channels.is_none() {
                    pending_channels = Some(parsed);
                } else {
                    return Err("--channels specified without a matching --add-release".to_string());
                }
            }
            "--retire" if i + 1 < args.len() => {
                i += 1;
                retires.push(args[i].clone());
            }
            "--revoke" if i + 1 < args.len() => {
                i += 1;
                revokes.push(PendingRevoke {
                    keyid: args[i].clone(),
                    reason: pending_reason.take(),
                });
            }
            "--reason" if i + 1 < args.len() => {
                i += 1;
                let parsed = parse_revoke_reason(&args[i])?;
                if let Some(last) = revokes.last_mut()
                    && last.reason.is_none()
                {
                    last.reason = Some(parsed);
                } else if pending_reason.is_none() {
                    pending_reason = Some(parsed);
                } else {
                    return Err("--reason specified without a matching --revoke".to_string());
                }
            }
            "--replace-root" if i + 2 < args.len() => {
                let old_id = args[i + 1].clone();
                let new_pub = PathBuf::from(&args[i + 2]);
                replace_roots.push((old_id, new_pub));
                i += 2;
            }
            "--expires" if i + 1 < args.len() => {
                i += 1;
                expires = Some(args[i].clone());
            }
            "--out" if i + 1 < args.len() => {
                i += 1;
                out_dir = Some(PathBuf::from(&args[i]));
            }
            other => return Err(format!("unexpected argument '{other}'")),
        }
        i += 1;
    }

    if pending_owner.is_some() {
        return Err("--owner requires --add-release <pub.pem>".to_string());
    }
    if pending_channels.is_some() {
        return Err("--channels requires --add-release <pub.pem>".to_string());
    }
    if pending_reason.is_some() {
        return Err("--reason requires --revoke <keyid>".to_string());
    }

    let prev_p = prev_path.ok_or("trust next requires --prev <trust-N.json>")?;
    let out = out_dir.ok_or("trust next requires --out <dir>")?;

    let prev_bytes = fs::read(&prev_p)
        .map_err(|e| format!("reading '{}': {e}", prev_p.display()))?;
    let prev = TrustFile::from_bytes(&prev_bytes)
        .map_err(|e| format!("parsing '{}': {e}", prev_p.display()))?;
    if prev.keys.values().any(|k| k.owner.as_deref() == Some(EVAL_OWNER)) {
        return Err("the evaluation chain stays at version 1; a new evaluation key gets a new root".to_string());
    }

    let mut next = prev.clone();
    next.version = prev
        .version
        .checked_add(1)
        .ok_or("trust version overflow")?;
    if let Some(exp) = expires {
        next.expires = exp;
    }

    for (old_id, new_pub_p) in replace_roots {
        let Some(pos) = next.root.keys.iter().position(|k| k == &old_id) else {
            return Err(format!("root keyid '{old_id}' is not in the current root set"));
        };
        let new_pem = read_pub_pem(&new_pub_p)?;
        let new_id = keyid(&new_pem)
            .map_err(|e| format!("reading new root key '{}': {e}", new_pub_p.display()))?;
        if new_id == old_id || next.keys.contains_key(&new_id) {
            return Err(format!("new root key '{new_id}' already exists in trust file"));
        }
        next.root.keys[pos] = new_id.clone();
        next.keys.remove(&old_id);
        let mut entry = root_key_entry(new_pem);
        entry.mldsa65 = pq_public_for(&new_pub_p, prev.format == TRUST_FORMAT_PQ)?;
        next.keys.insert(new_id, entry);
    }

    for add in adds {
        let owner = add
            .owner
            .ok_or_else(|| format!("--add-release '{}' requires --owner", add.pub_path.display()))?;
        let pem = read_pub_pem(&add.pub_path)?;
        let id = keyid(&pem)
            .map_err(|e| format!("reading release key '{}': {e}", add.pub_path.display()))?;
        if next.keys.contains_key(&id) {
            return Err(format!("key '{id}' already exists in trust file"));
        }
        next.keys.insert(
            id,
            KeyEntry {
                role: Role::Release,
                public: pem,
                status: Some(KeyStatus::Active),
                since: Some(next.version),
                retired: None,
                revoked: None,
                reason: None,
                owner: Some(owner),
                added: Some(next.version),
                channels: add.channels,
                mldsa65: pq_public_for(&add.pub_path, prev.format == TRUST_FORMAT_PQ)?,
            },
        );
    }

    for key_id in retires {
        let entry = next
            .keys
            .get_mut(&key_id)
            .ok_or_else(|| format!("unknown keyid '{key_id}' for --retire"))?;
        if entry.role != Role::Release {
            return Err(format!("key '{key_id}' is not a release key"));
        }
        if entry.status == Some(KeyStatus::Revoked) {
            return Err(format!("cannot retire already revoked key '{key_id}'"));
        }
        entry.status = Some(KeyStatus::Retired);
        entry.retired = Some(next.version);
    }

    for rev in revokes {
        let reason = rev
            .reason
            .ok_or_else(|| format!("--revoke '{}' requires --reason", rev.keyid))?;
        let entry = next
            .keys
            .get_mut(&rev.keyid)
            .ok_or_else(|| format!("unknown keyid '{}' for --revoke", rev.keyid))?;
        if entry.role != Role::Release {
            return Err(format!("key '{}' is not a release key", rev.keyid));
        }
        entry.status = Some(KeyStatus::Revoked);
        entry.revoked = Some(next.version);
        entry.reason = Some(reason);
    }

    refuse_eval_keys(&next)?;
    let next_bytes = next
        .to_canonical_bytes()
        .map_err(|e| format!("invalid trust-{}.json: {e}", next.version))?;
    let next_path = out.join(format!("trust-{}.json", next.version));
    write_new_file(&next_path, &next_bytes)?;

    println!("wrote {} (version {})", next_path.display(), next.version);
    Ok(())
}

fn cmd_trust_sign(args: &[String]) -> Result<(), String> {
    let mut key_path: Option<PathBuf> = None;
    let mut trust_path: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--key" if i + 1 < args.len() => {
                i += 1;
                key_path = Some(PathBuf::from(&args[i]));
            }
            other if !other.starts_with('-') && trust_path.is_none() => {
                trust_path = Some(PathBuf::from(other));
            }
            other => return Err(format!("unexpected argument '{other}'")),
        }
        i += 1;
    }

    let key_p = key_path.ok_or("trust sign requires --key <priv.pem>")?;
    let trust_p = trust_path.ok_or("trust sign requires <trust-N.json>")?;

    let trust_bytes = fs::read(&trust_p)
        .map_err(|e| format!("reading '{}': {e}", trust_p.display()))?;
    let trust = TrustFile::from_bytes(&trust_bytes)
        .map_err(|e| format!("validating '{}': {e}", trust_p.display()))?;
    let priv_pem = read_private_pem(&key_p)?;

    let entry = sign_entry(&trust_bytes, &priv_pem, &key_p, trust.format == TRUST_FORMAT_PQ)
        .map_err(|e| format!("signing '{}': {e}", trust_p.display()))?;
    let signer_id = entry.keyid.clone();

    let sig_path = sig_path_for(&trust_p)?;
    let mut sig_file = if sig_path.exists() {
        let existing = fs::read(&sig_path)
            .map_err(|e| format!("reading '{}': {e}", sig_path.display()))?;
        SigFile::from_bytes(&existing)
            .map_err(|e| format!("parsing '{}': {e}", sig_path.display()))?
    } else {
        SigFile::default()
    };

    add_signature(&mut sig_file, entry);
    let sig_bytes = sig_file
        .to_canonical_bytes()
        .map_err(|e| format!("serializing '{}': {e}", sig_path.display()))?;
    fs::write(&sig_path, &sig_bytes)
        .map_err(|e| format!("writing '{}': {e}", sig_path.display()))?;

    println!(
        "signed trust v{} with {} ({} signature(s)) -> {}",
        trust.version,
        signer_id,
        sig_file.signatures.len(),
        sig_path.display()
    );
    Ok(())
}

fn cmd_trust_verify(args: &[String]) -> Result<(), String> {
    let mut dir: Option<PathBuf> = None;
    for arg in args {
        if !arg.starts_with('-') && dir.is_none() {
            dir = Some(PathBuf::from(arg));
        } else {
            return Err(format!("unexpected argument '{arg}'"));
        }
    }
    let dir = dir.ok_or("trust verify requires <dir>")?;
    if !dir.is_dir() {
        return Err(format!("trust directory not found: '{}'", dir.display()));
    }

    let mut versions: Vec<(u64, PathBuf)> = Vec::new();
    let entries = fs::read_dir(&dir)
        .map_err(|e| format!("reading directory '{}': {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("reading entry in '{}': {e}", dir.display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(v) = parse_trust_filename(&name) {
            versions.push((v, entry.path()));
        }
    }
    versions.sort_by_key(|(v, _)| *v);

    if versions.is_empty() {
        return Err(format!("no trust-<N>.json files found in '{}'", dir.display()));
    }
    if versions[0].0 != 1 {
        return Err(format!(
            "missing trust-1.json in '{}' (lowest version found is {})",
            dir.display(),
            versions[0].0
        ));
    }

    let mut loaded: Vec<(u64, Vec<u8>, SigFile)> = Vec::with_capacity(versions.len());
    for (v, trust_p) in &versions {
        let trust_bytes = fs::read(trust_p)
            .map_err(|e| format!("reading '{}': {e}", trust_p.display()))?;
        let sig_p = dir.join(format!("trust-{v}.sig.json"));
        let sig_bytes = fs::read(&sig_p)
            .map_err(|e| format!("reading '{}': {e}", sig_p.display()))?;
        let sig = SigFile::from_bytes(&sig_bytes)
            .map_err(|e| format!("parsing '{}': {e}", sig_p.display()))?;
        loaded.push((*v, trust_bytes, sig));
    }

    let steps: Vec<(&[u8], &SigFile)> = loaded[1..]
        .iter()
        .map(|(_, bytes, sig)| (bytes.as_slice(), sig))
        .collect();
    let verified = verify_chain(&loaded[0].1, &loaded[0].2, &steps, SystemTime::now())
        .map_err(|e| format!("trust chain verification failed: {e}"))?;

    let latest_version = verified.trust.version;
    for (_, bytes, _) in &loaded {
        let tf = TrustFile::from_bytes(bytes)
            .map_err(|e| format!("parsing verified trust file: {e}"))?;
        let expired_note = if tf.version == latest_version && verified.expired {
            " [EXPIRED]"
        } else {
            ""
        };
        println!(
            "trust v{} (expires {}, root {}/{}, release threshold {}){expired_note}:",
            tf.version,
            tf.expires,
            tf.root.threshold,
            tf.root.keys.len(),
            tf.release.threshold
        );
        for (id, entry) in &tf.keys {
            match entry.role {
                Role::Root => {
                    println!("  {id} role=root");
                }
                Role::Release => {
                    let status = entry
                        .status
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "unknown".to_string());
                    let owner = entry.owner.as_deref().unwrap_or("");
                    let channels = match &entry.channels {
                        None => "dev,stable".to_string(),
                        Some(list) => list.join(","),
                    };
                    if let Some(reason) = entry.reason {
                        println!(
                            "  {id} role=release status={status} reason={reason} owner=\"{owner}\" channels={channels}"
                        );
                    } else {
                        println!(
                            "  {id} role=release status={status} owner=\"{owner}\" channels={channels}"
                        );
                    }
                }
            }
        }
    }

    Ok(())
}

fn root_key_entry(public: String) -> KeyEntry {
    KeyEntry {
        role: Role::Root,
        public,
        status: None,
        since: None,
        retired: None,
        revoked: None,
        reason: None,
        owner: None,
        added: None,
        channels: None,
        mldsa65: None,
    }
}

fn read_pub_pem(path: &Path) -> Result<String, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("reading public key '{}': {e}", path.display()))?;
    let mut normalized = raw.replace("\r\n", "\n");
    if !normalized.ends_with('\n') {
        normalized.push('\n');
    }
    Ok(normalized)
}

fn parse_channels_arg(raw: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for part in raw.split(',') {
        let ch = part.trim();
        if ch != "dev" && ch != "stable" {
            return Err(format!(
                "invalid channel '{ch}' in --channels '{raw}' (expected 'dev' or 'stable')"
            ));
        }
        if out.iter().any(|existing| existing == ch) {
            return Err(format!("duplicate channel '{ch}' in --channels '{raw}'"));
        }
        out.push(ch.to_string());
    }
    if out.is_empty() {
        return Err("--channels must not be empty".to_string());
    }
    out.sort();
    Ok(out)
}

fn parse_revoke_reason(raw: &str) -> Result<RevokeReason, String> {
    match raw {
        "compromised" => Ok(RevokeReason::Compromised),
        "lost-possibly-stolen" => Ok(RevokeReason::LostPossiblyStolen),
        other => Err(format!(
            "invalid --reason '{other}' (expected 'compromised' or 'lost-possibly-stolen')"
        )),
    }
}

fn sig_path_for(trust_path: &Path) -> Result<PathBuf, String> {
    let name = trust_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("invalid trust path '{}'", trust_path.display()))?;
    let sig_name = if let Some(stem) = name.strip_suffix(".json") {
        format!("{stem}.sig.json")
    } else {
        format!("{name}.sig.json")
    };
    Ok(trust_path.with_file_name(sig_name))
}

fn parse_trust_filename(name: &str) -> Option<u64> {
    let rest = name.strip_prefix("trust-")?.strip_suffix(".json")?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let v: u64 = rest.parse().ok()?;
    if v >= 1 && v.to_string() == rest {
        Some(v)
    } else {
        None
    }
}

fn cmd_key_check(args: &[String]) -> Result<(), String> {
    let mut key: Option<PathBuf> = None;
    let mut trust: Option<PathBuf> = None;
    let mut version: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--key" if i + 1 < args.len() => {
                i += 1;
                key = Some(PathBuf::from(&args[i]));
            }
            "--trust" if i + 1 < args.len() => {
                i += 1;
                trust = Some(PathBuf::from(&args[i]));
            }
            "--version" if i + 1 < args.len() => {
                i += 1;
                version = Some(args[i].clone());
            }
            other => return Err(format!("unexpected argument '{other}'")),
        }
        i += 1;
    }
    let key = key.ok_or("--key is required")?;
    let pem = read_private_pem(&key)?;
    match trust {
        Some(dir) => {
            let (id, owner) = require_active_release_key(&pem, &dir, version.as_deref())?;
            if trust_dir_is_pq(&dir)? {
                let seed = pq_seed(&key)?.ok_or_else(|| {
                    format!(
                        "'{}' has no ML-DSA-65 half ({}); run br-sign pq-keygen first",
                        key.display(),
                        pq_keys::pq_path(&key).display()
                    )
                })?;
                let listed = load_trust_dir(&dir, SystemTime::now())
                    .ok()
                    .and_then(|t| t.trust.keys.get(&id).and_then(|k| k.mldsa65.clone()));
                if listed.as_deref() != Some(br_trust::pq::public_from_seed(&seed).as_str()) {
                    return Err(format!(
                        "the ML-DSA-65 half of '{}' is not the one the trust file lists",
                        key.display()
                    ));
                }
            }
            println!("ok: {id} active owner=\"{owner}\"");
        }
        None => {
            let sk = SigningKey::from_pkcs8_pem(pem.trim())
                .map_err(|e| format!("invalid private key PEM: {e}"))?;
            let pub_pem = sk
                .verifying_key()
                .to_public_key_pem(LineEnding::LF)
                .map_err(|e| format!("encoding public key PEM: {e}"))?;
            println!("ok: {}", keyid(&pub_pem).map_err(|e| format!("computing key fingerprint: {e}"))?);
        }
    }
    Ok(())
}

fn channel_of(version: &str) -> &'static str {
    if version.contains('-') { "dev" } else { "stable" }
}

fn require_active_release_key(
    priv_pem: &str,
    trust_dir: &Path,
    version: Option<&str>,
) -> Result<(String, String), String> {
    let verified = load_trust_dir(trust_dir, SystemTime::now())
        .map_err(|e| format!("verifying trust dir '{}': {e}", trust_dir.display()))?;
    let sk = SigningKey::from_pkcs8_pem(priv_pem.trim())
        .map_err(|e| format!("invalid private key PEM: {e}"))?;
    let pub_pem = sk
        .verifying_key()
        .to_public_key_pem(LineEnding::LF)
        .map_err(|e| format!("encoding public key PEM: {e}"))?;
    let id = keyid(&pub_pem).map_err(|e| format!("computing key fingerprint: {e}"))?;
    let ver = verified.trust.version;
    if verified.expired {
        return Err(format!(
            "refusing to sign: trust v{ver} has expired; publish the next trust file first"
        ));
    }
    match verified.release_key_status(&id) {
        Some((KeyStatus::Active, entry)) => {
            if let Some(v) = version {
                let ch = channel_of(v);
                if !entry.allows_channel(ch) {
                    return Err(format!(
                        "refusing to sign: release key {id} is not allowed on the {ch} channel (version {v}) in trust v{ver}"
                    ));
                }
            }
            Ok((id, entry.owner.clone().unwrap_or_default()))
        }
        Some((status, _)) => Err(format!(
            "refusing to sign: release key {id} is {status} (must be active) in trust v{ver}"
        )),
        None => Err(format!(
            "refusing to sign: key {id} is not an active release key in trust v{ver}"
        )),
    }
}

fn copy_trust_files_into_layout(trust_dir: &Path, layout: &Path) -> Result<u64, String> {
    let verified = load_trust_dir(trust_dir, SystemTime::now())
        .map_err(|e| format!("verifying trust dir '{}': {e}", trust_dir.display()))?;
    let max_ver = verified.trust.version;

    let entries = fs::read_dir(layout)
        .map_err(|e| format!("reading layout directory '{}': {e}", layout.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("reading layout entry: {e}"))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_trust_file_name(&name) {
            let p = entry.path();
            if p.is_file() {
                fs::remove_file(&p)
                    .map_err(|e| format!("removing stale '{}': {e}", p.display()))?;
            }
        }
    }

    for ver in 1..=max_ver {
        for name in [format!("trust-{ver}.json"), format!("trust-{ver}.sig.json")] {
            let src = trust_dir.join(&name);
            let dst = layout.join(&name);
            fs::copy(&src, &dst).map_err(|e| {
                format!(
                    "copying '{}' to '{}': {e}",
                    src.display(),
                    dst.display()
                )
            })?;
        }
    }
    Ok(max_ver)
}

fn cmd_manifest(args: &[String]) -> Result<(), String> {
    let mut layout_dir: Option<PathBuf> = None;
    let mut key_path: Option<PathBuf> = None;
    let mut trust_dir: Option<PathBuf> = None;
    let mut version: Option<String> = None;
    let mut unsigned = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--unsigned" => unsigned = true,
            "--key" if i + 1 < args.len() => {
                i += 1;
                key_path = Some(PathBuf::from(&args[i]));
            }
            "--trust" if i + 1 < args.len() => {
                i += 1;
                trust_dir = Some(PathBuf::from(&args[i]));
            }
            "--version" if i + 1 < args.len() => {
                i += 1;
                version = Some(args[i].clone());
            }
            other if !other.starts_with('-') && layout_dir.is_none() => {
                layout_dir = Some(PathBuf::from(other));
            }
            other => return Err(format!("unexpected argument '{other}'")),
        }
        i += 1;
    }

    let dir = layout_dir.ok_or("manifest requires <layout dir>")?;
    if unsigned {
        if key_path.is_some() || trust_dir.is_some() {
            return Err("--unsigned takes no --key or --trust".to_string());
        }
        let ver = version.ok_or("manifest requires --version <v>")?;
        let manifest = build_manifest(&dir, &ver).map_err(|e| format!("building manifest: {e}"))?;
        let manifest_bytes = manifest
            .to_bytes()
            .map_err(|e| format!("serializing manifest: {e}"))?;
        let json_path = dir.join(INTEGRITY_JSON);
        let sig_path = dir.join(INTEGRITY_SIG_JSON);
        if sig_path.exists() {
            fs::remove_file(&sig_path)
                .map_err(|e| format!("removing stale '{}': {e}", sig_path.display()))?;
        }
        fs::write(&json_path, &manifest_bytes)
            .map_err(|e| format!("writing '{}': {e}", json_path.display()))?;
        println!(
            "hashed {} files (version {}, unsigned) -> {}",
            manifest.files.len(),
            manifest.version,
            json_path.display()
        );
        return Ok(());
    }
    let key_p = key_path.ok_or("manifest requires --key <private.pem>")?;
    let trust_p = trust_dir.ok_or("manifest requires --trust <trust dir>")?;
    let ver = version.ok_or("manifest requires --version <v>")?;

    let priv_pem = read_private_pem(&key_p)?;
    let (_key_id, owner) = require_active_release_key(&priv_pem, &trust_p, Some(ver.as_str()))?;

    let manifest = build_manifest(&dir, &ver).map_err(|e| format!("building manifest: {e}"))?;
    let manifest_bytes = manifest
        .to_bytes()
        .map_err(|e| format!("serializing manifest: {e}"))?;
    let sig = release_sig_bytes(&manifest_bytes, &priv_pem, &key_p, trust_dir_is_pq(&trust_p)?)
        .map_err(|e| format!("signing manifest: {e}"))?;

    let json_path = dir.join(INTEGRITY_JSON);
    let sig_path = dir.join(INTEGRITY_SIG_JSON);
    fs::write(&json_path, &manifest_bytes)
        .map_err(|e| format!("writing '{}': {e}", json_path.display()))?;
    fs::write(&sig_path, &sig).map_err(|e| format!("writing '{}': {e}", sig_path.display()))?;

    println!(
        "signed {} files (version {}, signer \"{}\") -> {}, {}",
        manifest.files.len(),
        manifest.version,
        owner,
        json_path.display(),
        sig_path.display()
    );
    Ok(())
}

fn cmd_verify(args: &[String]) -> Result<(), String> {
    let mut layout_dir: Option<PathBuf> = None;
    let mut trust_dir: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--trust" if i + 1 < args.len() => {
                i += 1;
                trust_dir = Some(PathBuf::from(&args[i]));
            }
            other if !other.starts_with('-') && layout_dir.is_none() => {
                layout_dir = Some(PathBuf::from(other));
            }
            other => return Err(format!("unexpected argument '{other}'")),
        }
        i += 1;
    }

    let dir = layout_dir.ok_or("verify requires <layout dir>")?;
    let trust_p = trust_dir.ok_or("verify requires --trust <trust dir>")?;

    let trust = load_trust_dir(&trust_p, SystemTime::now())
        .map_err(|e| format!("verifying trust dir '{}': {e}", trust_p.display()))?;
    let signed_by = check_dir(&dir, &trust, Purpose::Startup)
        .map_err(|e| format!("integrity check failed: {e}"))?;
    println!(
        "ok: {} (signed by {}, status={}, keyid={})",
        dir.display(),
        signed_by.owner,
        signed_by.status,
        signed_by.keyid
    );
    Ok(())
}

type PartResult = Result<Vec<u8>, String>;

fn compress_parts(files: &[(String, PathBuf, u64)], opts: SimpleFileOptions) -> Result<Vec<Vec<u8>>, String> {
    let workers = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 16);
    let chunk = files.len().div_ceil(workers * 4).max(1);
    let chunks: Vec<&[(String, PathBuf, u64)]> = files.chunks(chunk).collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results: Vec<std::sync::Mutex<Option<PartResult>>> =
        (0..chunks.len()).map(|_| std::sync::Mutex::new(None)).collect();
    std::thread::scope(|s| {
        for _ in 0..workers.min(chunks.len()) {
            s.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(part) = chunks.get(i) else { break };
                let r = compress_part(part, opts);
                *results[i].lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
            });
        }
    });
    results
        .into_iter()
        .map(|m| {
            m.into_inner()
                .unwrap_or_else(|e| e.into_inner())
                .unwrap_or_else(|| Err("compression worker stopped".to_string()))
        })
        .collect()
}

fn compress_part(files: &[(String, PathBuf, u64)], opts: SimpleFileOptions) -> Result<Vec<u8>, String> {
    let mut w = ZipWriter::new(io::Cursor::new(Vec::new()));
    for (entry_name, full_path, _) in files {
        w.start_file(entry_name, opts)
            .map_err(|e| format!("starting zip entry '{entry_name}': {e}"))?;
        let mut src = File::open(full_path).map_err(|e| format!("opening '{}': {e}", full_path.display()))?;
        io::copy(&mut src, &mut w).map_err(|e| format!("writing zip entry '{entry_name}': {e}"))?;
    }
    w.finish()
        .map(|c| c.into_inner())
        .map_err(|e| format!("finishing compressed part: {e}"))
}

fn cmd_pack(args: &[String]) -> Result<(), String> {
    let mut stub_path: Option<PathBuf> = None;
    let mut layout_dir: Option<PathBuf> = None;
    let mut trust_dir: Option<PathBuf> = None;
    let mut version: Option<String> = None;
    let mut out_file: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--stub" if i + 1 < args.len() => {
                i += 1;
                stub_path = Some(PathBuf::from(&args[i]));
            }
            "--layout" if i + 1 < args.len() => {
                i += 1;
                layout_dir = Some(PathBuf::from(&args[i]));
            }
            "--trust" if i + 1 < args.len() => {
                i += 1;
                trust_dir = Some(PathBuf::from(&args[i]));
            }
            "--version" if i + 1 < args.len() => {
                i += 1;
                version = Some(args[i].clone());
            }
            "--out" if i + 1 < args.len() => {
                i += 1;
                out_file = Some(PathBuf::from(&args[i]));
            }
            other => return Err(format!("unexpected argument '{other}'")),
        }
        i += 1;
    }

    let stub = stub_path.ok_or("pack requires --stub <br-installer.exe>")?;
    let layout = layout_dir.ok_or("pack requires --layout <dir>")?;
    let ver = version.ok_or("pack requires --version <v>")?;
    let out = out_file.ok_or("pack requires --out <file>")?;

    if !stub.is_file() {
        return Err(format!("stub executable not found: '{}'", stub.display()));
    }
    if !layout.is_dir() {
        return Err(format!("layout directory not found: '{}'", layout.display()));
    }
    if ver.trim().is_empty() {
        return Err("version must not be empty".to_string());
    }

    if let Some(ref trust_p) = trust_dir {
        copy_trust_files_into_layout(trust_p, &layout)?;
    } else if layout.join(INTEGRITY_JSON).exists() || layout.join(INTEGRITY_SIG_JSON).exists() {
        return Err("pack requires --trust <dir> when packing a signed layout".to_string());
    }

    if let Some(parent) = out.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("creating parent dir '{}': {e}", parent.display()))?;
    }

    let mut rel_files: Vec<(String, PathBuf, u64)> = Vec::new();
    collect_layout_files(&layout, "", &mut rel_files)?;
    rel_files.sort_by_key(|a| a.0.to_ascii_lowercase());

    let total_bytes: u64 = rel_files
        .iter()
        .map(|(_, _, sz)| *sz)
        .fold(0u64, u64::saturating_add);
    let manifest = SetupManifest {
        version: ver,
        files: rel_files.len() as u64,
        bytes: total_bytes,
    };

    let tmp_zip = out.with_extension(format!("payload-{}.zip.tmp", std::process::id()));
    let pack_res = (|| -> Result<(), String> {
        let zip_file = File::create(&tmp_zip)
            .map_err(|e| format!("creating temp zip '{}': {e}", tmp_zip.display()))?;
        let mut writer = ZipWriter::new(zip_file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

        let manifest_json = serde_json::to_string(&manifest)
            .map_err(|e| format!("serializing {SETUP_JSON}: {e}"))?;
        writer
            .start_file(SETUP_JSON, opts)
            .map_err(|e| format!("starting {SETUP_JSON}: {e}"))?;
        writer
            .write_all(manifest_json.as_bytes())
            .map_err(|e| format!("writing {SETUP_JSON}: {e}"))?;

        for part in compress_parts(&rel_files, opts)? {
            let mut archive = zip::ZipArchive::new(io::Cursor::new(part))
                .map_err(|e| format!("reading compressed part: {e}"))?;
            for i in 0..archive.len() {
                let entry = archive
                    .by_index_raw(i)
                    .map_err(|e| format!("reading compressed entry {i}: {e}"))?;
                writer
                    .raw_copy_file(entry)
                    .map_err(|e| format!("copying compressed entry {i}: {e}"))?;
            }
        }
        writer
            .finish()
            .map_err(|e| format!("finishing zip '{}': {e}", tmp_zip.display()))?;

        let trailer = append_payload(&stub, &tmp_zip, &out)
            .map_err(|e| format!("appending payload to '{}': {e}", out.display()))?;
        println!(
            "packed {} files ({} bytes uncompressed, {} bytes compressed, sha256 {}) -> {}",
            manifest.files,
            manifest.bytes,
            trailer.length,
            trailer.sha256_hex(),
            out.display()
        );
        Ok(())
    })();

    let _ = fs::remove_file(&tmp_zip);
    pack_res
}

fn collect_layout_files(
    root: &Path,
    prefix: &str,
    out: &mut Vec<(String, PathBuf, u64)>,
) -> Result<(), String> {
    let dir = if prefix.is_empty() {
        root.to_path_buf()
    } else {
        root.join(prefix)
    };
    let entries =
        fs::read_dir(&dir).map_err(|e| format!("reading directory '{}': {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("reading entry in '{}': {e}", dir.display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let path = entry.path();
        let meta = entry
            .metadata()
            .map_err(|e| format!("reading metadata for '{}': {e}", path.display()))?;
        if meta.is_dir() {
            collect_layout_files(root, &rel, out)?;
        } else if meta.is_file() {
            if rel.eq_ignore_ascii_case(SETUP_EXE) || rel.eq_ignore_ascii_case(SETUP_JSON) {
                continue;
            }
            out.push((rel.replace('\\', "/"), path, meta.len()));
        }
    }
    Ok(())
}

const NO_EVAL_UPDATE: &str = "hand-check builds have no update.json; the evaluation key does not sign updates";

fn cmd_update(args: &[String]) -> Result<(), String> {
    let mut installer_path: Option<PathBuf> = None;
    let mut version: Option<String> = None;
    let mut key_path: Option<PathBuf> = None;
    let mut trust_dir: Option<PathBuf> = None;
    let mut classic_trust: Option<PathBuf> = None;
    let mut out_dir: Option<PathBuf> = None;
    let mut unsigned = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--unsigned" => unsigned = true,
            "--classic-trust" if i + 1 < args.len() => {
                i += 1;
                classic_trust = Some(PathBuf::from(&args[i]));
            }
            "--installer" if i + 1 < args.len() => {
                i += 1;
                installer_path = Some(PathBuf::from(&args[i]));
            }
            "--version" if i + 1 < args.len() => {
                i += 1;
                version = Some(args[i].clone());
            }
            "--key" if i + 1 < args.len() => {
                i += 1;
                key_path = Some(PathBuf::from(&args[i]));
            }
            "--trust" if i + 1 < args.len() => {
                i += 1;
                trust_dir = Some(PathBuf::from(&args[i]));
            }
            "--out" if i + 1 < args.len() => {
                i += 1;
                out_dir = Some(PathBuf::from(&args[i]));
            }
            other => return Err(format!("unexpected argument '{other}'")),
        }
        i += 1;
    }

    let inst = installer_path.ok_or("update requires --installer <path>")?;
    let ver = version.ok_or("update requires --version <v>")?;
    if unsigned {
        if key_path.is_some() || trust_dir.is_some() || classic_trust.is_some() {
            return Err("--unsigned takes no --key, --trust or --classic-trust".to_string());
        }
        let out = out_dir.ok_or("update requires --out <dir>")?;
        let manifest = UpdateManifest::from_installer(&inst, &ver)
            .map_err(|e| format!("building update manifest: {e}"))?;
        let bytes = manifest.to_bytes().map_err(|e| format!("serializing update manifest: {e}"))?;
        fs::create_dir_all(&out).map_err(|e| format!("creating '{}': {e}", out.display()))?;
        for name in [UPDATE_SIG_JSON, UPDATE_PQ_SIG_JSON] {
            let p = out.join(name);
            if p.exists() {
                fs::remove_file(&p).map_err(|e| format!("removing stale '{}': {e}", p.display()))?;
            }
        }
        let json_path = out.join(UPDATE_JSON);
        fs::write(&json_path, &bytes).map_err(|e| format!("writing '{}': {e}", json_path.display()))?;
        println!(
            "hashed update {} ({}, {} bytes, unsigned) -> {}",
            manifest.version,
            manifest.installer,
            manifest.size,
            json_path.display()
        );
        return Ok(());
    }
    let key_p = key_path.ok_or("update requires --key <private.pem>")?;
    let trust_p = trust_dir.ok_or("update requires --trust <trust dir>")?;
    let out = out_dir.ok_or("update requires --out <dir>")?;
    if trust_dir_is_eval(&trust_p)? {
        return Err(NO_EVAL_UPDATE.to_string());
    }

    let priv_pem = read_private_pem(&key_p)?;
    let (_key_id, owner) = require_active_release_key(&priv_pem, &trust_p, Some(ver.as_str()))?;

    let manifest = UpdateManifest::from_installer(&inst, &ver)
        .map_err(|e| format!("building update manifest: {e}"))?;
    let bytes = manifest.to_bytes().map_err(|e| format!("serializing update manifest: {e}"))?;
    let pq = trust_dir_is_pq(&trust_p)?;
    let mut sigs: Vec<(&str, Vec<u8>)> = Vec::new();
    if pq {
        sigs.push((UPDATE_PQ_SIG_JSON, release_sig_bytes(&bytes, &priv_pem, &key_p, true)?));
        if let Some(classic) = &classic_trust {
            if trust_dir_is_pq(classic)? {
                return Err("--classic-trust must hold the classical (format 1) chain".to_string());
            }
            require_active_release_key(&priv_pem, classic, Some(ver.as_str()))?;
            sigs.push((UPDATE_SIG_JSON, release_sig_bytes(&bytes, &priv_pem, &key_p, false)?));
        }
    } else {
        sigs.push((UPDATE_SIG_JSON, release_sig_bytes(&bytes, &priv_pem, &key_p, false)?));
    }

    fs::create_dir_all(&out).map_err(|e| format!("creating '{}': {e}", out.display()))?;
    let json_path = out.join(UPDATE_JSON);
    fs::write(&json_path, &bytes).map_err(|e| format!("writing '{}': {e}", json_path.display()))?;
    let mut written = Vec::new();
    for (name, sig) in &sigs {
        let p = out.join(name);
        fs::write(&p, sig).map_err(|e| format!("writing '{}': {e}", p.display()))?;
        written.push(p.display().to_string());
    }
    let sig_path = written.join(", ");

    println!(
        "signed update {} ({}, {} bytes, signer \"{}\") -> {}, {}",
        manifest.version,
        manifest.installer,
        manifest.size,
        owner,
        json_path.display(),
        sig_path
    );
    Ok(())
}

fn cmd_emergency(args: &[String]) -> Result<(), String> {
    let mut given: BTreeMap<&str, &str> = BTreeMap::new();
    for pair in args.chunks(2) {
        match pair {
            [name, value] if ["--update", "--class", "--reason", "--since", "--out"].contains(&name.as_str()) => {
                given.insert(name, value);
            }
            _ => return Err(format!("unexpected argument '{}'", pair[0])),
        }
    }
    let need = |name: &str| given.get(name).copied().ok_or(format!("emergency requires {name}"));
    let update = Path::new(need("--update")?);
    let made = EmergencyManifest::from_update(update, need("--class")?, need("--reason")?, need("--since")?)
        .map_err(|e| format!("emergency mark: {e}"))?;
    let out = Path::new(need("--out")?);
    fs::create_dir_all(out).map_err(|e| format!("creating '{}': {e}", out.display()))?;
    for name in [EMERGENCY_SIG_JSON, EMERGENCY_PQ_SIG_JSON] {
        let p = out.join(name);
        if p.exists() {
            fs::remove_file(&p).map_err(|e| format!("removing stale '{}': {e}", p.display()))?;
        }
    }
    let p = out.join(EMERGENCY_JSON);
    let bytes = made.to_bytes().map_err(|e| format!("emergency mark: {e}"))?;
    fs::write(&p, bytes).map_err(|e| format!("writing '{}': {e}", p.display()))?;
    println!(
        "emergency mark for {} since {} ({}: {}, unsigned) -> {}",
        made.version,
        made.emergency_since,
        made.class,
        made.reason,
        p.display()
    );
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FileKind {
    Integrity,
    Update,
    Emergency,
}

impl FileKind {
    fn signed_bytes(self, bytes: &[u8]) -> Vec<u8> {
        match self {
            Self::Emergency => br_integrity::emergency_signed_bytes(bytes),
            Self::Integrity | Self::Update => bytes.to_vec(),
        }
    }

    // PRIVACY: a mark is only signed or accepted next to the update.json it names, so it cannot be moved to another release.
    fn check_beside(self, file: &Path, bytes: &[u8]) -> Result<(), String> {
        if self != Self::Emergency {
            return Ok(());
        }
        let update = file.with_file_name(UPDATE_JSON);
        let of = fs::read(&update).map_err(|e| format!("reading '{}': {e}", update.display()))?;
        EmergencyManifest::from_bytes(bytes).and_then(|m| m.is_for(&of)).map_err(|e| e.to_string())
    }
}

fn parse_kind(s: &str) -> Result<FileKind, String> {
    match s {
        "integrity" => Ok(FileKind::Integrity),
        "update" => Ok(FileKind::Update),
        "emergency" => Ok(FileKind::Emergency),
        other => Err(format!("--kind must be integrity, update or emergency (got '{other}')")),
    }
}

fn file_version(kind: FileKind, bytes: &[u8]) -> Result<String, String> {
    match kind {
        FileKind::Integrity => br_integrity::IntegrityManifest::from_bytes(bytes)
            .map(|m| m.version)
            .map_err(|e| format!("not a valid integrity.json: {e}")),
        FileKind::Update => UpdateManifest::from_bytes(bytes)
            .map(|m| m.version)
            .map_err(|e| format!("not a valid update.json: {e}")),
        FileKind::Emergency => EmergencyManifest::from_bytes(bytes)
            .map(|m| m.version)
            .map_err(|e| format!("not a valid emergency.json: {e}")),
    }
}

struct FileArgs {
    file: PathBuf,
    kind: FileKind,
    key: Option<PathBuf>,
    trust: PathBuf,
    classic: Option<PathBuf>,
    version: Option<String>,
    out: Option<PathBuf>,
}

fn parse_file_args(args: &[String], cmd: &str) -> Result<FileArgs, String> {
    let mut file = None;
    let mut kind = None;
    let mut key = None;
    let mut trust = None;
    let mut classic = None;
    let mut version = None;
    let mut out = None;
    let mut i = 0;
    while i < args.len() {
        let next = |i: usize| args.get(i + 1).cloned().ok_or(format!("{} needs a value", args[i]));
        match args[i].as_str() {
            "--kind" => {
                kind = Some(parse_kind(&next(i)?)?);
                i += 1;
            }
            "--key" => {
                key = Some(PathBuf::from(next(i)?));
                i += 1;
            }
            "--trust" => {
                trust = Some(PathBuf::from(next(i)?));
                i += 1;
            }
            "--classic-trust" => {
                classic = Some(PathBuf::from(next(i)?));
                i += 1;
            }
            "--version" => {
                version = Some(next(i)?);
                i += 1;
            }
            "--out" => {
                out = Some(PathBuf::from(next(i)?));
                i += 1;
            }
            other if !other.starts_with('-') && file.is_none() => file = Some(PathBuf::from(other)),
            other => return Err(format!("unexpected argument '{other}'")),
        }
        i += 1;
    }
    Ok(FileArgs {
        file: file.ok_or(format!("{cmd} requires <file>"))?,
        kind: kind.ok_or(format!("{cmd} requires --kind integrity|update|emergency"))?,
        key,
        trust: trust.ok_or(format!("{cmd} requires --trust <trust dir>"))?,
        classic,
        version,
        out,
    })
}

fn sig_names(kind: FileKind, pq: bool, classic: bool) -> Vec<(&'static str, bool)> {
    match (kind, pq) {
        (FileKind::Integrity, _) => vec![(INTEGRITY_SIG_JSON, pq)],
        (FileKind::Update, true) if classic => vec![(UPDATE_PQ_SIG_JSON, true), (UPDATE_SIG_JSON, false)],
        (FileKind::Update, true) => vec![(UPDATE_PQ_SIG_JSON, true)],
        (FileKind::Update, false) => vec![(UPDATE_SIG_JSON, false)],
        (FileKind::Emergency, true) if classic => vec![(EMERGENCY_PQ_SIG_JSON, true), (EMERGENCY_SIG_JSON, false)],
        (FileKind::Emergency, true) => vec![(EMERGENCY_PQ_SIG_JSON, true)],
        (FileKind::Emergency, false) => vec![(EMERGENCY_SIG_JSON, false)],
    }
}

fn cmd_sign_file(args: &[String]) -> Result<(), String> {
    let a = parse_file_args(args, "sign-file")?;
    let key_p = a.key.clone().ok_or("sign-file requires --key <private.pem>")?;
    let ver = a.version.clone().ok_or("sign-file requires --version <v>")?;
    let bytes = fs::read(&a.file).map_err(|e| format!("reading '{}': {e}", a.file.display()))?;
    let listed = file_version(a.kind, &bytes)?;
    if listed != ver {
        return Err(format!("refusing to sign: the file is for version {listed}, not {ver}"));
    }
    a.kind.check_beside(&a.file, &bytes)?;
    if a.kind != FileKind::Integrity && trust_dir_is_eval(&a.trust)? {
        return Err(NO_EVAL_UPDATE.to_string());
    }
    let priv_pem = read_private_pem(&key_p)?;
    let (_key_id, owner) = require_active_release_key(&priv_pem, &a.trust, Some(ver.as_str()))?;
    let pq = trust_dir_is_pq(&a.trust)?;
    if a.kind == FileKind::Integrity && a.classic.is_some() {
        return Err("--classic-trust only applies to --kind update and emergency".to_string());
    }
    if let Some(classic) = &a.classic {
        if !pq {
            return Err("--classic-trust needs a hybrid (format 2) --trust".to_string());
        }
        if trust_dir_is_pq(classic)? {
            return Err("--classic-trust must hold the classical (format 1) chain".to_string());
        }
        require_active_release_key(&priv_pem, classic, Some(ver.as_str()))?;
    }
    let out = a
        .out
        .clone()
        .unwrap_or_else(|| a.file.parent().map(Path::to_path_buf).unwrap_or_default());
    fs::create_dir_all(&out).map_err(|e| format!("creating '{}': {e}", out.display()))?;
    let mut written = Vec::new();
    for (name, hybrid) in sig_names(a.kind, pq, a.classic.is_some()) {
        let sig = release_sig_bytes(&a.kind.signed_bytes(&bytes), &priv_pem, &key_p, hybrid)?;
        let p = out.join(name);
        fs::write(&p, &sig).map_err(|e| format!("writing '{}': {e}", p.display()))?;
        written.push(p.display().to_string());
    }
    println!(
        "signed {} (version {ver}, signer \"{owner}\") -> {}",
        a.file.display(),
        written.join(", ")
    );
    Ok(())
}

fn cmd_verify_file(args: &[String]) -> Result<(), String> {
    let a = parse_file_args(args, "verify-file")?;
    if a.key.is_some() {
        return Err("verify-file takes no --key".to_string());
    }
    let bytes = fs::read(&a.file).map_err(|e| format!("reading '{}': {e}", a.file.display()))?;
    let ver = file_version(a.kind, &bytes)?;
    if let Some(v) = &a.version
        && *v != ver
    {
        return Err(format!("the file is for version {ver}, not {v}"));
    }
    a.kind.check_beside(&a.file, &bytes)?;
    let dir = a.file.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut chains = vec![(a.trust.clone(), trust_dir_is_pq(&a.trust)?)];
    if let Some(c) = &a.classic {
        chains.push((c.clone(), trust_dir_is_pq(c)?));
    }
    for (trust_p, pq) in chains {
        let trust = load_trust_dir(&trust_p, SystemTime::now())
            .map_err(|e| format!("verifying trust dir '{}': {e}", trust_p.display()))?;
        let name = match (a.kind, pq) {
            (FileKind::Integrity, _) => INTEGRITY_SIG_JSON,
            (FileKind::Update, true) => UPDATE_PQ_SIG_JSON,
            (FileKind::Update, false) => UPDATE_SIG_JSON,
            (FileKind::Emergency, true) => EMERGENCY_PQ_SIG_JSON,
            (FileKind::Emergency, false) => EMERGENCY_SIG_JSON,
        };
        let sig_p = dir.join(name);
        let sig = fs::read(&sig_p).map_err(|e| format!("reading '{}': {e}", sig_p.display()))?;
        let purpose = Purpose::Update {
            channel: channel_of(&ver).to_string(),
        };
        let by = br_integrity::verify_manifest_signature(&a.kind.signed_bytes(&bytes), &sig, &trust, purpose)
            .map_err(|e| format!("{}: {e}", sig_p.display()))?;
        println!("ok: {} signed by {} (trust v{})", sig_p.display(), by.keyid, trust.trust.version);
    }
    Ok(())
}

fn write_new_file(path: &Path, data: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("creating parent dir '{}': {e}", parent.display()))?;
    }
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| format!("creating '{}': {e}", path.display()))?;
    f.write_all(data)
        .map_err(|e| format!("writing '{}': {e}", path.display()))
}
