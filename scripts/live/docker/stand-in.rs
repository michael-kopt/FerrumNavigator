// Stands in for docker.exe in the suite "docker": the virtual machine has no
// Docker. Its one container is a folder "box" beside it with the Unix programs
// of Git for Windows. Real containers are for run.ps1.
use std::process::{Command, exit};

fn main() {
    let here = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
    let words: Vec<String> = std::env::args().skip(1).collect();
    let say = |text: &str| -> ! { eprintln!("{text}"); exit(1) };
    if here.join("off.txt").exists() {
        say("failed to connect to the docker API at npipe:////./pipe/dockerDesktopLinuxEngine; check if the path is correct and if the daemon is running");
    }
    // What was asked, for the suite to look at.
    use std::io::Write;
    if let Ok(mut log) = std::fs::File::options().append(true).open(here.join("asked.txt")) {
        let _ = writeln!(log, "{}", words.join(" "));
    }
    if here.join("denied.txt").exists() && std::env::var_os("FN_ROOT").is_none() {
        say("permission denied while trying to connect to the docker API at unix:///var/run/docker.sock");
    }
    if words[0] == "ps" {
        print!("web\tnginx:1.27\tUp 3 hours\nbare\tscratch-thing\tUp 2 days\n");
        return;
    }
    if words.iter().any(|w| w == "-it") {
        std::thread::sleep(std::time::Duration::from_secs(60));
        return;
    }
    if words.iter().any(|w| w == "bare") {
        say("OCI runtime exec failed: exec failed: unable to start container process: exec: \"sh\": executable file not found in $PATH");
    }
    if here.join("stopped.txt").exists() {
        say("Error response from daemon: container 0a1b is not running");
    }
    let root = here.join("box");
    // A command to run in a folder, or a shell that reads what to do.
    let after = |word: &str| words.iter().position(|w| w == word).and_then(|at| words.get(at + 1));
    let run = match (after("-w"), after("-c")) {
        (Some(folder), Some(command)) => vec!["-c", "cd \"$1\" && eval \"$2\"", "sh", folder, command],
        _ => Vec::new(),
    };
    let ended = Command::new(root.join(r"usr\bin\sh.exe"))
        .args(run)
        .env_clear()
        .env("PATH", root.join(r"usr\bin"))
        .env("SystemRoot", std::env::var_os("SystemRoot").unwrap())
        .env("LC_ALL", "C")
        .current_dir(root.join("work"))
        .status();
    exit(ended.map_or(1, |status| status.code().unwrap_or(1)));
}
