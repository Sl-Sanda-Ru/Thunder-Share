//! Local Windows firewall diagnostics and an explicit, user-triggered elevated repair.
//! Rule checks cannot determine whether the other computer or third-party software blocks traffic.

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Checking,
    Ready,
    Blocked,
    MissingRules,
    Unknown(String),
    Unsupported,
}

pub fn check(tcp: u16, udp: u16) -> Status {
    imp::check(tcp, udp)
}

pub fn allow(tcp: u16, udp: u16) -> Result<(), String> {
    imp::allow(tcp, udp)
}

pub fn open_settings() {
    imp::open_settings()
}

#[cfg_attr(not(windows), allow(dead_code))]
#[derive(serde::Deserialize)]
struct Profile {
    bit: u32,
    enabled: bool,
    allow_rules: bool,
    default_allow: bool,
}

#[cfg_attr(not(windows), allow(dead_code))]
#[derive(serde::Deserialize)]
struct Rule {
    profiles: u32,
    block: bool,
    /// A port-scoped rule that applies to any program (not tied to this executable).
    #[serde(default)]
    any_program: bool,
    protocol: String,
    #[serde(deserialize_with = "one_or_many")]
    ports: Vec<String>,
    unrestricted: bool,
}

#[cfg_attr(not(windows), allow(dead_code))]
#[derive(serde::Deserialize)]
struct Report {
    profiles: Vec<Profile>,
    /// Profiles (bits) of the networks connected now; `None` when Windows could not say.
    #[serde(default, deserialize_with = "opt_one_or_many")]
    active: Option<Vec<u32>>,
    #[serde(default, deserialize_with = "one_or_many")]
    rules: Vec<Rule>,
}

/// Windows PowerShell 5.1 can serialise a one-element array as a bare value; accept both.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum OneOrMany<T> {
    Many(Vec<T>),
    One(T),
}

#[cfg_attr(not(windows), allow(dead_code))]
fn one_or_many<'de, D, T>(d: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    Ok(opt_one_or_many(d)?.unwrap_or_default())
}

#[cfg_attr(not(windows), allow(dead_code))]
fn opt_one_or_many<'de, D, T>(d: D) -> Result<Option<Vec<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    Ok(<Option<OneOrMany<T>> as serde::Deserialize>::deserialize(d)?.map(|v| match v {
        OneOrMany::Many(v) => v,
        OneOrMany::One(x) => vec![x],
    }))
}

#[cfg_attr(not(windows), allow(dead_code))]
fn port_matches(ports: &[String], want: u16) -> bool {
    ports.iter().flat_map(|p| p.split(',')).any(|p| {
        let p = p.trim();
        p.eq_ignore_ascii_case("any")
            || p == "*"
            || p.parse::<u16>() == Ok(want)
            || p.split_once('-').is_some_and(|(a, b)| {
                a.trim().parse::<u16>().ok().zip(b.trim().parse::<u16>().ok()).is_some_and(|(a, b)| a <= want && want <= b)
            })
    })
}

#[cfg_attr(not(windows), allow(dead_code))]
fn evaluate(json: &str, tcp: u16, udp: u16) -> Status {
    let report = match serde_json::from_str::<Report>(json.trim_start_matches('\u{feff}')) {
        Ok(r) => r,
        Err(e) => return Status::Unknown(format!("Could not read firewall status: {e}")),
    };
    if ![1, 2, 4].iter().all(|bit| report.profiles.iter().any(|p| p.bit == *bit)) {
        return Status::Unknown("Windows did not return all firewall profiles".into());
    }
    // Only the profiles of networks in use matter (a Domain profile on a home PC never
    // applies). If Windows could not list the connected networks, check every profile.
    let in_use = |bit: u32| report.active.as_ref().filter(|a| !a.is_empty()).is_none_or(|a| a.contains(&bit));
    let mut missing = false;
    for profile in report.profiles.iter().filter(|p| p.enabled && in_use(p.bit)) {
        if !profile.allow_rules {
            return Status::Blocked;
        }
        for (protocol, number, port) in [("TCP", "6", tcp), ("UDP", "17", udp)] {
            let matches = |r: &&Rule| {
                (r.profiles == 0 || r.profiles & profile.bit != 0)
                    && (r.protocol.eq_ignore_ascii_case(protocol) || r.protocol == number || r.protocol == "256" || r.protocol == "Any")
                    && port_matches(&r.ports, port)
            };
            // A block scoped to this executable always counts; a program-agnostic block
            // only when it covers every address and interface.
            if report.rules.iter().filter(matches).any(|r| r.block && (!r.any_program || r.unrestricted)) {
                return Status::Blocked;
            }
            if !profile.default_allow && !report.rules.iter().filter(matches).any(|r| !r.block && r.unrestricted) {
                missing = true;
            }
        }
    }
    if missing {
        Status::MissingRules
    } else {
        Status::Ready
    }
}

/// PowerShell single-quoted strings have just one escape: doubled apostrophes.
#[cfg_attr(not(windows), allow(dead_code))]
fn ps_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

#[cfg_attr(not(windows), allow(dead_code))]
fn repair_script(exe: &str, tcp: u16, udp: u16, err_file: &str) -> String {
    format!(
        "$exe = {}; $tcp = {tcp}; $udp = {udp}; $errFile = {}\n{}",
        ps_literal(exe),
        ps_literal(err_file),
        include_str!("firewall/allow.ps1")
    )
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    fn powershell() -> Command {
        // Use the system copy, not a program found on PATH or in the working directory.
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let mut c = Command::new(std::path::PathBuf::from(root).join("System32/WindowsPowerShell/v1.0/powershell.exe"));
        c.args(["-NoLogo", "-NoProfile", "-NonInteractive"]).creation_flags(0x0800_0000);
        c
    }

    fn run(script: &str, timeout: Option<Duration>) -> Result<String, String> {
        use std::io::Read;
        let mut child = powershell()
            .args(["-Command", script])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Could not start Windows firewall command: {e}"))?;
        // Drain both pipes while waiting so verbose error output cannot deadlock the worker.
        let mut stdout = child.stdout.take().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        let out = std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = stdout.read_to_end(&mut b);
            b
        });
        let err = std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = stderr.read_to_end(&mut b);
            b
        });
        let start = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break s,
                Ok(None) if timeout.is_none_or(|limit| start.elapsed() < limit) => std::thread::sleep(Duration::from_millis(100)),
                result => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(match result {
                        Err(e) => e.to_string(),
                        _ => "Windows firewall command timed out; check Windows Firewall settings before retrying".into(),
                    });
                }
            }
        };
        let output = out.join().unwrap_or_default();
        let error = err.join().unwrap_or_default();
        if !status.success() {
            return Err(format!(
                "Firewall command failed or administrator approval was cancelled. {}",
                String::from_utf8_lossy(&error).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&output).into_owned())
    }

    pub fn check(tcp: u16, udp: u16) -> Status {
        let exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => return Status::Unknown(e.to_string()),
        };
        let script = format!("$exe = {}\n{}", ps_literal(&exe.to_string_lossy()), include_str!("firewall/check.ps1"));
        match run(&script, Some(Duration::from_secs(30))) {
            Ok(json) => evaluate(&json, tcp, udp),
            Err(e) => Status::Unknown(e),
        }
    }

    pub fn allow(tcp: u16, udp: u16) -> Result<(), String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        // The elevated helper runs in a hidden window and cannot share our pipes, so it
        // reports errors through a file in the user's temp folder.
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let err_file = std::env::temp_dir().join(format!("thunder-share-firewall-{}-{nonce}.txt", std::process::id()));
        let script = repair_script(&exe.to_string_lossy(), tcp, udp, &err_file.to_string_lossy());
        // Encode the elevated script as UTF-16 Base64 in PowerShell so paths, spaces,
        // quotes and metacharacters never become command-line syntax in the child.
        let launcher = format!(
            "$ErrorActionPreference = 'Stop'; $code = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes({})); \
             try {{ $p = Start-Process -FilePath (Join-Path $PSHOME 'powershell.exe') -Verb RunAs -WindowStyle Hidden -Wait -PassThru \
             -ArgumentList ('-NoProfile -NonInteractive -WindowStyle Hidden -EncodedCommand ' + $code); exit $p.ExitCode }} \
             catch {{ Write-Error $_ -ErrorAction Continue; exit 1 }}",
            ps_literal(&script)
        );
        let result = run(&launcher, None);
        let detail = std::fs::read_to_string(&err_file).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let _ = std::fs::remove_file(&err_file);
        match (result, detail) {
            (Ok(_), _) => Ok(()),
            (Err(_), Some(d)) => Err(format!("Could not change the firewall rules: {d}")),
            (Err(e), None) => Err(e),
        }
    }

    pub fn open_settings() {
        let _ = Command::new("control.exe").args(["/name", "Microsoft.WindowsFirewall", "/page", "pageConfigureApps"]).spawn();
    }
}

#[cfg(not(windows))]
mod imp {
    use super::Status;
    pub fn check(_: u16, _: u16) -> Status {
        Status::Unsupported
    }
    pub fn allow(_: u16, _: u16) -> Result<(), String> {
        Err("Automatic firewall repair is available on Windows only".into())
    }
    pub fn open_settings() {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn report(rules: serde_json::Value) -> serde_json::Value {
        json!({"profiles": ([1, 2, 4].map(|bit| json!({"bit": bit, "enabled": true, "allow_rules": true, "default_allow": false}))), "rules": rules})
    }
    fn rule(profile: u32, protocol: &str, ports: &[&str], block: bool) -> serde_json::Value {
        json!({"profiles":profile, "protocol":protocol, "ports":ports, "block":block, "unrestricted":true})
    }
    #[test]
    fn combines_profiles_and_port_ranges() {
        let rules =
            json!([rule(1, "TCP", &["47000-47200"], false), rule(6, "6", &["47100,48000"], false), rule(0, "UDP", &["Any"], false)]);
        assert_eq!(evaluate(&report(rules).to_string(), 47100, 47101), Status::Ready);
        assert_eq!(evaluate(&report(json!([rule(2, "Any", &["Any"], false)])).to_string(), 47100, 47101), Status::MissingRules);
    }
    #[test]
    fn blocks_override_allow_and_any_protocol_still_checks_ports() {
        let r = report(json!([rule(0, "Any", &["Any"], false), rule(4, "TCP", &["47100"], true)]));
        assert_eq!(evaluate(&r.to_string(), 47100, 47101), Status::Blocked);
        let r = report(json!([rule(0, "Any", &["47101"], false)]));
        assert_eq!(evaluate(&r.to_string(), 47100, 47101), Status::MissingRules);
        let r = report(json!([rule(0, "Any", &["Any"], false), rule(4, "TCP", &["80"], true)]));
        assert_eq!(evaluate(&r.to_string(), 47100, 47101), Status::Ready);
    }
    #[test]
    fn unknown_is_never_ready_and_restricted_rules_are_not_enough() {
        assert!(matches!(evaluate("", 47100, 47101), Status::Unknown(_)));
        assert!(matches!(evaluate("{}", 47100, 47101), Status::Unknown(_)));
        let mut r = report(json!([rule(0, "Any", &["Any"], false)]));
        r["rules"][0]["unrestricted"] = json!(false);
        assert_eq!(evaluate(&r.to_string(), 47100, 47101), Status::MissingRules);
        r["profiles"][2]["allow_rules"] = json!(false);
        assert_eq!(evaluate(&r.to_string(), 47100, 47101), Status::Blocked);
        r["profiles"] = json!([]);
        assert!(matches!(evaluate(&r.to_string(), 47100, 47101), Status::Unknown(_)));
    }
    #[test]
    fn disabled_firewall_does_not_need_allow_rules() {
        let mut r = report(json!([]));
        for p in r["profiles"].as_array_mut().unwrap() {
            p["enabled"] = json!(false);
        }
        assert_eq!(evaluate(&r.to_string(), 47100, 47101), Status::Ready);
    }
    #[test]
    fn only_profiles_in_use_need_rules() {
        // Allowed on Private and Public only; a home PC (Private network) is ready even though
        // the Domain profile has no rule.
        let mut r = report(json!([rule(6, "Any", &["Any"], false)]));
        assert_eq!(evaluate(&r.to_string(), 47100, 47101), Status::MissingRules, "no network info: every profile");
        r["active"] = json!([2]);
        assert_eq!(evaluate(&r.to_string(), 47100, 47101), Status::Ready);
        r["active"] = json!(4); // PowerShell 5.1 may unwrap a one-element array
        assert_eq!(evaluate(&r.to_string(), 47100, 47101), Status::Ready);
        r["active"] = json!([1, 2]);
        assert_eq!(evaluate(&r.to_string(), 47100, 47101), Status::MissingRules);
        r["active"] = json!([]);
        assert_eq!(evaluate(&r.to_string(), 47100, 47101), Status::MissingRules, "no connected network: every profile");
        r["active"] = json!(null);
        assert_eq!(evaluate(&r.to_string(), 47100, 47101), Status::MissingRules);
        // A block on an unused profile does not matter either.
        let mut r = report(json!([rule(0, "Any", &["Any"], false), rule(1, "TCP", &["47100"], true)]));
        r["active"] = json!([4]);
        assert_eq!(evaluate(&r.to_string(), 47100, 47101), Status::Ready);
    }
    #[test]
    fn port_scoped_rules_for_any_program() {
        let any = |profile: u32, protocol: &str, ports: &[&str], block: bool, unrestricted: bool| {
            let mut r = rule(profile, protocol, ports, block);
            r["any_program"] = json!(true);
            r["unrestricted"] = json!(unrestricted);
            r
        };
        let r = report(json!([any(0, "TCP", &["47100"], false, true), any(0, "UDP", &["47000-47200"], false, true)]));
        assert_eq!(evaluate(&r.to_string(), 47100, 47101), Status::Ready);
        let r = report(json!([rule(0, "Any", &["Any"], false), any(0, "TCP", &["47100"], true, true)]));
        assert_eq!(evaluate(&r.to_string(), 47100, 47101), Status::Blocked);
        // A program-agnostic block limited to some addresses does not block everyone.
        let r = report(json!([rule(0, "Any", &["Any"], false), any(0, "TCP", &["47100"], true, false)]));
        assert_eq!(evaluate(&r.to_string(), 47100, 47101), Status::Ready);
        // Single port serialised as a bare string.
        let mut r = report(json!([rule(0, "TCP", &[], false), rule(0, "UDP", &["47101"], false)]));
        r["rules"][0]["ports"] = json!("47100");
        assert_eq!(evaluate(&r.to_string(), 47100, 47101), Status::Ready);
    }
    #[test]
    fn repair_quotes_executable_paths_as_data() {
        let exe = "C:\\O'Brien\\$(throw 'oops')\\tshare-gui.exe";
        let script = repair_script(exe, 48100, 48101, "C:\\Temp\\it's.txt");
        assert!(script.starts_with(
            "$exe = 'C:\\O''Brien\\$(throw ''oops'')\\tshare-gui.exe'; $tcp = 48100; $udp = 48101; $errFile = 'C:\\Temp\\it''s.txt'"
        ));
        assert_eq!(ps_literal("a\"b`$c"), "'a\"b`$c'");
    }
}
