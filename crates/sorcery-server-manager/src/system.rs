use anyhow::Result;
#[cfg(any(target_os = "linux", windows, test))]
use anyhow::{Context, ensure};
use std::path::Path;
#[cfg(any(target_os = "linux", windows))]
use std::process::Command;

#[cfg(any(target_os = "linux", windows))]
pub use platform::{firewall, install, uninstall, unit};

#[cfg(any(target_os = "linux", windows))]
fn profile(root: &Path) -> String {
    let normalized: std::path::PathBuf = root.components().collect();
    let hash = blake3::hash(normalized.as_os_str().as_encoded_bytes());
    format!("sorcery-server-{}", &hash.to_hex()[..32])
}

#[cfg(any(target_os = "linux", windows))]
fn run(program: &str, args: &[&str]) -> Result<()> {
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let output = command
        .args(args)
        .output()
        .with_context(|| format!("running {program}"))?;
    ensure!(
        output.status.success(),
        "{program} ({}): {} {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim(),
        String::from_utf8_lossy(&output.stdout).trim()
    );
    Ok(())
}

#[cfg(target_os = "linux")]
mod platform {
    use super::*;
    use std::{env, fs, io::Write, path::PathBuf};

    fn unit_dir() -> Result<PathBuf> {
        let config = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| {
                env::var_os("HOME")
                    .map(PathBuf::from)
                    .filter(|p| p.is_absolute())
                    .map(|p| p.join(".config"))
            })
            .context("Set HOME or XDG_CONFIG_HOME to an absolute path")?;
        Ok(config.join("systemd/user"))
    }

    fn argument(path: &Path) -> Result<String> {
        let text = path.to_str().context("systemd requires UTF-8 paths")?;
        ensure!(
            !text.contains(char::is_control),
            "control character in path"
        );
        Ok(text
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%"))
    }

    fn render(server: &Path, root: &Path) -> Result<String> {
        // ':' disables systemd's $VAR expansion for the entire command.
        Ok(format!(
            "[Unit]\nDescription=SorceryVoice server\n\n\
             [Service]\nType=simple\nExecStart=\":{}\" run --root \"{}\"\n\
             Restart=on-failure\nRestartSec=5s\n\n\
             [Install]\nWantedBy=default.target\n",
            argument(server)?,
            argument(root)?
        ))
    }

    pub fn unit(root: &Path) -> Result<String> {
        render(
            &std::path::absolute(crate::server_exe()?)?,
            &std::path::absolute(root)?,
        )
    }

    pub fn install(root: &Path) -> Result<String> {
        let root = std::path::absolute(root)?;
        let name = format!("{}.service", profile(&root));
        let contents = unit(&root)?;
        let dir = unit_dir()?;
        fs::create_dir_all(&dir)?;
        let path = dir.join(&name);
        let mut file = tempfile::NamedTempFile::new_in(&dir)?;
        file.write_all(contents.as_bytes())?;
        file.persist(&path)
            .with_context(|| format!("writing {}", path.display()))?;
        run("systemctl", &["--user", "daemon-reload"])?;
        run("systemctl", &["--user", "enable", &name])?;
        Ok(format!("Enabled {}", path.display()))
    }

    pub fn uninstall(root: &Path) -> Result<String> {
        let name = format!("{}.service", profile(&std::path::absolute(root)?));
        let path = unit_dir()?.join(&name);
        if path.try_exists()? {
            run("systemctl", &["--user", "disable", &name])?;
            fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
        }
        run("systemctl", &["--user", "daemon-reload"])?;
        Ok(format!("Removed {}", path.display()))
    }

    pub fn firewall(port: u16) -> Result<String> {
        ensure!(port != 0, "UDP port must be nonzero");
        Ok(format!(
            "ufw:\nsudo ufw allow {port}/udp\n\n\
             firewalld:\nsudo firewall-cmd --permanent --add-port={port}/udp\n\
             sudo firewall-cmd --reload"
        ))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn literal_paths_and_no_injected_directives() {
            let server = Path::new("/opt/My Server/bin");
            let root = Path::new(r#"/tmp/a "b"\%i ${HOME}; x"#);
            let text = render(server, root).unwrap();
            assert!(text.lines().any(|line| line
                == r#"ExecStart=":/opt/My Server/bin" run --root "/tmp/a \"b\"\\%%i ${HOME}; x""#));
            assert!(render(server, Path::new("/tmp/a\nExecStart=/bin/false")).is_err());
        }

        #[test]
        fn separate_profiles_and_udp_rules() {
            assert_ne!(
                profile(Path::new("/a/default")),
                profile(Path::new("/b/default"))
            );
            let instructions = firewall(9987).unwrap();
            assert!(instructions.contains("ufw allow 9987/udp"));
            assert!(instructions.contains("--add-port=9987/udp"));
            assert!(firewall(0).is_err());
        }
    }
}

#[cfg(any(windows, test))]
fn startup(manager: &Path, root: &Path) -> Result<String> {
    let manager = manager.to_str().context("invalid manager path")?;
    let root = root.to_str().context("invalid profile path")?;
    for path in [manager, root] {
        ensure!(
            !path.contains('"') && !path.contains(char::is_control),
            "invalid Windows path"
        );
    }
    // Double trailing backslashes before the closing argument quote (e.g. C:\).
    let suffix = &root[root.trim_end_matches('\\').len()..];
    let line = format!("\"{manager}\" --cli start --root \"{root}{suffix}\"");
    ensure!(
        line.encode_utf16().count() <= 260,
        "HKCU Run command exceeds 260 characters"
    );
    Ok(line)
}

#[cfg(windows)]
mod platform {
    use super::*;

    const RUN: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

    pub fn unit(root: &Path) -> Result<String> {
        // The release GUI manager uses the Windows subsystem (no console).
        startup(&std::env::current_exe()?, &std::path::absolute(root)?)
    }

    pub fn install(root: &Path) -> Result<String> {
        let root = std::path::absolute(root)?;
        let name = profile(&root);
        let line = unit(&root)?;
        run(
            "reg.exe",
            &["add", RUN, "/v", &name, "/t", "REG_SZ", "/d", &line, "/f"],
        )?;
        Ok(format!("Enabled {RUN}\\{name}"))
    }

    pub fn uninstall(root: &Path) -> Result<String> {
        let name = profile(&std::path::absolute(root)?);
        run("reg.exe", &["delete", RUN, "/v", &name, "/f"])?;
        Ok(format!("Removed {RUN}\\{name}"))
    }

    pub fn firewall(port: u16) -> Result<String> {
        ensure!(port != 0, "UDP port must be nonzero");
        run(
            "netsh.exe",
            &[
                "advfirewall",
                "firewall",
                "add",
                "rule",
                &format!("name=SorceryVoice UDP {port}"),
                "dir=in",
                "action=allow",
                "protocol=UDP",
                &format!("localport={port}"),
            ],
        )
        .context("Adding a firewall rule requires administrator privileges")?;
        Ok(format!("Allowed inbound UDP {port}"))
    }
}

#[cfg(test)]
#[test]
fn windows_run_quotes_paths() {
    let exe = Path::new(r"C:\Program Files\manager.exe");
    assert_eq!(
        startup(exe, Path::new(r"C:\A & B\")).unwrap(),
        r#""C:\Program Files\manager.exe" --cli start --root "C:\A & B\\""#
    );
    assert!(startup(exe, Path::new("x\" --other")).is_err());
    assert!(startup(exe, Path::new(&"a".repeat(260))).is_err());
}

#[cfg(not(any(target_os = "linux", windows)))]
pub fn unit(_: &Path) -> Result<String> {
    anyhow::bail!("Autostart requires Linux or Windows")
}

#[cfg(not(any(target_os = "linux", windows)))]
pub use self::unit as install;
#[cfg(not(any(target_os = "linux", windows)))]
pub use self::unit as uninstall;

#[cfg(not(any(target_os = "linux", windows)))]
pub fn firewall(_: u16) -> Result<String> {
    anyhow::bail!("Firewall configuration requires Linux or Windows")
}
