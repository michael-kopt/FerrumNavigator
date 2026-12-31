// The shell of the server in the suite "docker": sshd starts it for whatever
// is asked. It has the Unix programs of the stand-in's container, and no SFTP.
use std::process::{Command, exit};

fn main() {
    let root = std::env::current_exe().unwrap().parent().unwrap().join("box");
    let asked = std::env::var("SSH_ORIGINAL_COMMAND").unwrap_or_default();
    if asked.is_empty() || asked.contains(".exe") {
        eprintln!("not found: {asked}");
        exit(127);
    }
    let ended = Command::new(root.join(r"usr\bin\sh.exe"))
        .args(["-c", &asked])
        .env_clear()
        .env("PATH", root.join(r"usr\bin"))
        .env("SystemRoot", std::env::var_os("SystemRoot").unwrap())
        .current_dir(root.join("work"))
        .status();
    exit(ended.map_or(1, |status| status.code().unwrap_or(1)));
}
