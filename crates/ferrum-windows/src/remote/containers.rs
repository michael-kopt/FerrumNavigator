//! Docker containers on this computer, reached with `docker.exe`, and on
//! servers with SSH, reached with the `docker` there.
//!
//! `docker exec` starts a shell in the container; [`shells`] does the rest.
//! Nothing is installed in the container, and one that is stopped is not
//! started. One on a server is called `web@nas`: names of containers have no
//! such sign in them.

use std::collections::HashSet;
use std::ffi::OsString;
use std::io::{self, ErrorKind};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use ferrum_core::remote::device;
use ferrum_core::remote::servers;
use ferrum_core::remote::shell_files::Client;
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

use crate::remote::shells::{self, Shell};
use crate::remote::ssh;

/// A running container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Container {
    pub name: String,
    pub image: String,
    /// Such as "Up 3 hours".
    pub status: String,
}

/// Servers on which the user wants Docker to be asked as root, until the
/// program ends.
static BY_SUDO: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);

fn by_sudo() -> std::sync::MutexGuard<'static, HashSet<String>> {
    BY_SUDO.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether Docker on this server is asked as root.
pub fn uses_sudo(server: &str) -> bool {
    by_sudo().contains(&server.to_lowercase())
}

pub fn use_sudo(server: &str, on: bool) {
    match on {
        true => by_sudo().insert(server.to_lowercase()),
        false => by_sudo().remove(&server.to_lowercase()),
    };
}

/// Docker on the server is not for this user.
#[derive(Debug)]
struct NotAllowed(String);

impl std::error::Error for NotAllowed {}

impl std::fmt::Display for NotAllowed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Whether asking Docker as root may help.
pub fn needs_root(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|e| e.is::<NotAllowed>())
}

/// Lets [`device`] reach containers.
pub fn register() {
    device::register(device::Kind::Container, Arc::new(shells::Shells));
}

/// The container that a path is in, and the server that has it.
pub fn parts(path: &Path) -> (String, Option<String>) {
    let name = device::name_of(path).unwrap_or_default();
    match name.split_once('@') {
        Some((container, server)) => (container.to_owned(), Some(server.to_owned())),
        None => (name, None),
    }
}

pub fn root(container: &str, server: Option<&str>) -> PathBuf {
    match server {
        Some(server) => device::root_at(device::Kind::Container, &format!("{container}@{server}")),
        None => device::root_at(device::Kind::Container, container),
    }
}

fn docker() -> Command {
    let mut program = PathBuf::from("docker.exe");
    let on_path = std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(&program).is_file()));
    if !on_path && let Some(files) = std::env::var_os("ProgramFiles") {
        // Installed after this program was started.
        let usual = Path::new(&files).join(r"Docker\Docker\resources\bin\docker.exe");
        if usual.is_file() {
            program = usual;
        }
    }
    let mut command = Command::new(program);
    command.creation_flags(CREATE_NO_WINDOW.0);
    command
}

/// What the script says when the server has no Docker.
const NO_DOCKER: &str = "no-docker-there";

/// A command for the shell of a server, whichever that is. On a NAS the
/// program is where only terminals look.
fn there(script: &str) -> String {
    let script = format!(
        "PATH=$PATH:/usr/local/bin:/opt/bin:/snap/bin; command -v docker >/dev/null 2>&1 || {{ \
         echo {NO_DOCKER} >&2; exit 127; }}; {script}"
    );
    format!("exec sh -c {}", ssh::quoted(&script))
}

/// The containers that run, on a server or on this computer, by name. It may
/// take some seconds, and the user may be asked for a password.
pub fn running(server: Option<&str>) -> io::Result<Vec<Container>> {
    // Docker itself makes tabs of these.
    let format = r"{{.Names}}\t{{.Image}}\t{{.Status}}";
    if let Some(name) = server {
        let script = format!("exec docker ps --format \"{format}\"");
        let (worked, output, said) = ssh::output(name, &there(&script), uses_sudo(name))?;
        return match worked {
            true => Ok(listed(&output)),
            false => Err(explain("", server, &said)),
        };
    }
    let output = docker()
        .args(["ps", "--format", format])
        .stdin(Stdio::null())
        .output()
        .map_err(cannot_start)?;
    if !output.status.success() {
        return Err(explain("", None, &String::from_utf8_lossy(&output.stderr)));
    }
    Ok(listed(&String::from_utf8_lossy(&output.stdout)))
}

/// The number of the container that a path is in. Another one gets the same
/// name when it is made anew, and has other files then.
pub fn id_of(path: &Path) -> Option<String> {
    let (name, server) = parts(path);
    if !is_name(&name) {
        return None;
    }
    let format = "{{.Id}}";
    let (worked, output) = if let Some(server) = server {
        let script = format!("exec docker inspect --type container --format \"{format}\" {name}");
        let (worked, output, _) = ssh::output(&server, &there(&script), uses_sudo(&server)).ok()?;
        (worked, output)
    } else {
        let output = docker()
            .args(["inspect", "--type", "container", "--format", format, &name])
            .stdin(Stdio::null())
            .output()
            .ok()?;
        let said = String::from_utf8_lossy(&output.stdout).into_owned();
        (output.status.success(), said)
    };
    let id = output.trim();
    (worked && !id.is_empty()).then(|| id.to_owned())
}

fn listed(said: &str) -> Vec<Container> {
    let container = |line: &str| {
        let mut fields = line.split('\t');
        // Links of the old kind add names such as "web/db".
        let mut names = fields.next()?.split(',').filter(|name| is_name(name));
        Some(Container {
            name: names.next()?.to_owned(),
            image: fields.next()?.to_owned(),
            status: fields.next()?.to_owned(),
        })
    };
    let mut all: Vec<Container> = said.lines().filter_map(container).collect();
    all.sort_by_key(|container| container.name.to_lowercase());
    all
}

/// Whether Docker allows the name. Nothing else goes to its command line.
fn is_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphanumeric())
        && bytes.all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

fn cannot_start(error: io::Error) -> io::Error {
    if error.kind() != ErrorKind::NotFound {
        return io::Error::new(error.kind(), format!("Docker cannot be started: {error}"));
    }
    io::Error::new(
        ErrorKind::NotFound,
        "Docker is not installed on this computer: there is no docker.exe.",
    )
}

/// Why Docker did not do it, from what it said.
fn explain(name: &str, server: Option<&str>, said: &str) -> io::Error {
    let said = said.trim();
    let has = |words: &[&str]| words.iter().any(|word| said.contains(word));
    let on = server.map_or(String::new(), |server| format!(" on {server}"));
    let (kind, text) = if has(&[NO_DOCKER]) {
        let text = format!("There is no Docker{on}: the program docker was not found.");
        (ErrorKind::NotFound, text)
    } else if has(&["permission denied while trying to connect"]) {
        let text = format!(
            "Docker{on} does not let this user in. Remote > Containers can ask it as root."
        );
        return io::Error::new(ErrorKind::PermissionDenied, NotAllowed(text));
    } else if has(&["No such container"]) {
        let text = format!("There is no container called {name}{on}.");
        (ErrorKind::NotFound, text)
    } else if has(&["is not running"]) {
        let text = format!("The container {name} is stopped. Start it first.");
        (ErrorKind::NotConnected, text)
    } else if has(&["is paused"]) {
        let text = format!("The container {name} is paused. Let it go on first.");
        (ErrorKind::NotConnected, text)
    } else if has(&["executable file not found", "no such file or directory"]) && has(&["exec"]) {
        let text = format!(
            "The container {name} has no shell (sh), so its files cannot be reached. Some small \
             images have only the program itself."
        );
        (ErrorKind::Unsupported, text)
    } else if has(&[
        "daemon running",
        "docker daemon",
        "Docker daemon",
        "docker API",
        "error during connect",
        "docker_engine",
    ]) {
        let text = match server {
            Some(_) => format!("Docker does not answer{on}. It may not be started there."),
            None => "Docker does not answer. Start Docker Desktop, and wait until it runs.".into(),
        };
        (ErrorKind::NotConnected, text)
    } else if name.is_empty() {
        (ErrorKind::Other, format!("Docker{on} says: {said}"))
    } else {
        let text = format!("Cannot open the container {name}{on}:\n{said}");
        (ErrorKind::Other, text)
    };
    io::Error::new(kind, text)
}

/// Starts a shell in the container of `path`.
pub fn open(path: &Path, may_ask: bool) -> io::Result<Shell> {
    let (name, server) = parts(path);
    let server = server.as_deref();
    if !is_name(&name) {
        return Err(explain(&name, server, "No such container"));
    }
    let as_root = device::is_as_root(path);
    if let Some(on) = server {
        let user = if as_root { "-u 0 " } else { "" };
        let command = there(&format!("exec docker exec -i {user}-e LC_ALL=C {name} sh"));
        let opened = ssh::shell_by(on, &command, may_ask, uses_sudo(on))?;
        return opened.map_err(|said| explain(&name, server, &said));
    }
    let mut child = docker()
        .args(["exec", "-i"])
        .args(as_root.then_some(["-u", "0"]).iter().flatten())
        .args(["-e", "LC_ALL=C", &name, "sh"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(cannot_start)?;
    let ends = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let (Some(input), Some(output), Some(errors)) = ends else {
        return Err(io::Error::other("docker.exe cannot be used."));
    };
    let said = ssh::listen(errors);
    match Client::new(input, output, &ssh::secret()) {
        Ok(client) => Ok(Shell::new(client, child)),
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            let mut said = said
                .recv_timeout(Duration::from_secs(1))
                .unwrap_or_default();
            // Some versions say it on the other way.
            said.push_str(&format!("\n{error}"));
            Err(explain(&name, None, &said))
        }
    }
}

/// The folder in which programs of the container start.
pub fn connect(name: &str) -> io::Result<PathBuf> {
    shells::start(device::root_at(device::Kind::Container, name)).map_err(ssh::told_already)
}

/// Runs a command in a folder of a container, see [`ssh::run`]. If the folder is
/// gone Docker runs nothing.
pub fn run(folder: &Path, command: &str) -> io::Result<ssh::Running> {
    let (name, server) = parts(folder);
    if !is_name(&name) {
        return Err(explain(&name, server.as_deref(), "No such container"));
    }
    let as_root = device::is_as_root(folder);
    let folder = String::from_utf8_lossy(&servers::remote_path(folder)).into_owned();
    if let Some(server) = server {
        let user = if as_root { "-u 0 " } else { "" };
        let (folder, command) = (ssh::quoted(&folder), ssh::quoted(command));
        let script = format!("exec docker exec {user}-w {folder} {name} sh -c {command}");
        let on = device::root_at(device::Kind::Ssh, &server);
        return ssh::run_there(&on, there(&script), uses_sudo(&server));
    }
    let mut program = docker();
    program
        .arg("exec")
        .args(as_root.then_some(["-u", "0"]).iter().flatten());
    program.args(["-w", &folder, &name, "sh", "-c", command]);
    program.stdout(Stdio::piped()).stderr(Stdio::piped());
    ssh::run_here(program)
}

/// The command for a terminal in a folder of a container.
pub fn terminal(folder: &Path) -> io::Result<Command> {
    let (name, server) = parts(folder);
    if !is_name(&name) {
        return Err(explain(&name, server.as_deref(), "No such container"));
    }
    let user = match device::is_as_root(folder) {
        true => &["-u", "0"][..],
        false => &[],
    };
    let folder = String::from_utf8_lossy(&servers::remote_path(folder)).into_owned();
    let shell = "command -v bash >/dev/null 2>&1 && exec bash; exec sh";
    if let Some(server) = server {
        let (folder, shell) = (ssh::quoted(&folder), ssh::quoted(shell));
        let user = if user.is_empty() { "" } else { "-u 0 " };
        let script = format!("exec docker exec -it {user}-w {folder} {name} sh -c {shell}");
        let mut script = there(&script);
        if uses_sudo(&server) {
            script = ssh::by_sudo_in_terminal(&script);
        }
        return ssh::terminal(&server, Some(OsString::from(script)));
    }
    let mut command = docker();
    command.args(["exec", "-it"]).args(user);
    command.args(["-w", &folder, &name, "sh", "-c", shell]);
    Ok(command)
}

#[cfg(test)]
mod tests {
    use std::ops::ControlFlow;
    use std::time::{Instant, SystemTime};

    use ferrum_core::jobs::job::{Answer, Keep, Options, Report, Verify};
    use ferrum_core::jobs::plan::Operation;
    use ferrum_core::remote::device::{Duplicate, Modes};

    use super::*;

    #[test]
    fn containers_are_listed_by_name() {
        let said = "web\tnginx:1.27\tUp 3 hours\nweb/db,Data_1\tpostgres\tUp 2 days (healthy)\n";
        let all = listed(said);
        let names: Vec<&str> = all.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["Data_1", "web"]);
        assert_eq!(all[1].image, "nginx:1.27");
        assert!(is_name("a.b-c_1") && !is_name("--privileged") && !is_name("a b") && !is_name(""));
    }

    #[test]
    fn docker_is_put_into_plain_words() {
        let told = |said: &str| explain("web", None, said).to_string();
        let off =
            "failed to connect to the docker API at npipe:////./pipe/dockerDesktopLinuxEngine";
        assert!(told(off).contains("Start Docker Desktop"));
        assert!(
            told("Error response from daemon: No such container: web").contains("no container")
        );
        assert!(told("container 1f is not running").contains("stopped"));
        let none = "OCI runtime exec failed: exec: \"sh\": executable file not found in $PATH";
        assert!(told(none).contains("no shell"));
        assert!(told("something else").contains("something else"));
        let there = |said: &str| explain("web", Some("nas"), said).to_string();
        let denied = "permission denied while trying to connect to the docker API at unix:///x";
        assert!(there(denied).contains("Docker on nas does not let this user in"));
        assert!(there(NO_DOCKER).contains("no Docker on nas"));
        let off = "Cannot connect to the Docker daemon at unix:///x. Is the docker daemon running?";
        assert!(there(off).contains("does not answer on nas"));
    }

    #[test]
    fn a_container_on_a_server_has_both_names() {
        let path = root("web", Some("my nas")).join("etc");
        assert_eq!(parts(&path), ("web".into(), Some("my nas".into())));
        assert_eq!(servers::remote_path(&path), b"/etc");
        assert_eq!(parts(&root("web", None)), ("web".into(), None));
        // Quotes in quotes, as the folder may have any name.
        let command = terminal(&root("web", Some("nas")).join("it's")).unwrap();
        let last = command
            .get_args()
            .last()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(last.starts_with("exec sh -c 'PATH="), "{last}");
        assert!(
            last.contains(r"-w '\''/it'\''\'\'''\''s'\'' web sh -c"),
            "{last}"
        );
    }

    /// `scripts/live/docker/run.ps1` runs it with containers of its own.
    #[test]
    #[ignore = "needs containers, see scripts/live/docker/run.ps1"]
    fn a_real_container() {
        let Ok(names) = std::env::var("FERRUM_CONTAINERS") else {
            return println!("FERRUM_CONTAINERS is not set");
        };
        register();
        let running = running(None).unwrap();
        for name in names.split(',') {
            assert!(running.iter().any(|c| c.name == name), "{name}");
            use_all_of_it(&device::root_at(device::Kind::Container, name));
        }
        let failed = |name| connect(name).unwrap_err().to_string();
        assert!(
            failed("fn-box-bare").contains("no shell"),
            "{}",
            failed("fn-box-bare")
        );
        assert!(
            failed("fn-box-stopped").contains("stopped"),
            "{}",
            failed("fn-box-stopped")
        );
        assert!(failed("fn-box-none").contains("no container"));
        for name in names.split(',') {
            commands_run_in(&device::root_at(device::Kind::Container, name));
        }
        let boxes: Vec<PathBuf> = names
            .split(',')
            .map(|name| device::root_at(device::Kind::Container, name))
            .collect();
        boxes.iter().for_each(|root| copies_there(root));
        boxes.iter().for_each(|root| many_names_change(root));
        for (name, root) in names.split(',').zip(&boxes) {
            synchronizes(name, root);
        }
        from_one_to_another(&boxes[0].join("work"), &boxes[1].join("work"));
        someone_without_rights();
        a_full_disk();
    }

    /// The same script runs it, with a server in a container of its own.
    #[test]
    #[ignore = "needs a server, see scripts/live/docker/run.ps1"]
    fn a_real_container_on_a_server() {
        let Ok(port) = std::env::var("FERRUM_SHELL_PORT") else {
            return println!("FERRUM_SHELL_PORT is not set");
        };
        register();
        ssh::register();
        let server = |name: &str, user: &str| ferrum_core::remote::servers::Server {
            host: "127.0.0.1".into(),
            user: user.into(),
            port: port.clone(),
            ..ferrum_core::remote::servers::Server::named(name)
        };
        let (all, some) = (server("FnBox", "root"), server("fnplain", "key"));
        ssh::set_own(&[all.clone(), some.clone()]);

        // The server itself has no SFTP and no sftp-server.
        let test = ssh::test(all.clone()).unwrap();
        let said = test.said.recv().unwrap().unwrap();
        assert!(said.contains("through its shell"), "{said}");
        let work = device::root_at(device::Kind::Ssh, "FnBox").join("work");
        let started = Instant::now();
        assert_eq!(ssh::connect(&all).unwrap(), work);
        println!("connected in {:?}", started.elapsed());
        use_all_of_it(&device::root_at(device::Kind::Ssh, "FnBox"));
        assert_eq!(
            ssh::connect(&some).unwrap(),
            device::root_at(device::Kind::Ssh, "fnplain").join(r"home\key")
        );
        let denied = put(
            &device::root_at(device::Kind::Ssh, "fnplain").join(r"etc\x"),
            "x",
        )
        .unwrap_err();
        assert_eq!(denied.kind(), ErrorKind::PermissionDenied);
        // As after a program start: the panel is the first to ask.
        ssh::set_own(&[]);
        ssh::set_own(std::slice::from_ref(&all));
        assert!(names(&work).contains(&"sub".to_owned()));

        let found = running(Some("FnBox")).unwrap();
        assert!(found.iter().any(|c| c.name == "fn-box-far"));
        assert_eq!(
            connect("fn-box-far@FnBox").unwrap(),
            root("fn-box-far", Some("FnBox")).join("work")
        );
        let far = root("fn-box-far", Some("FnBox"));
        use_all_of_it(&far);
        commands_run_in(&far);
        copies_there(&device::root_at(device::Kind::Ssh, "FnBox"));
        from_one_to_another(&work, &far.join("work"));
        synchronizes("by-shell", &device::root_at(device::Kind::Ssh, "FnBox"));
        synchronizes("far", &far);
        // This user gets files and nothing else, so it all goes through here.
        let files = server("FnFiles", "files");
        ssh::set_own(&[all.clone(), files.clone()]);
        let home = ssh::connect(&files).unwrap();
        assert!(!ssh::is_by_shell(&home));
        put(&home.join("a"), "x").unwrap();
        let how = Duplicate {
            size: 1,
            modified: None,
            owner: false,
        };
        let done = device::duplicate(&home.join("a"), &home.join("b"), how, &mut |_| true);
        assert_eq!(done.unwrap_err().kind(), ErrorKind::Unsupported);
        device::remove(&home.join("a")).unwrap();
        for folder in ["one", "two"] {
            device::make_folder(&home.join(folder)).unwrap();
        }
        from_one_to_another(&home.join("one"), &home.join("two"));
        device::make_folder(&home.join("synced")).unwrap();
        crate::window::sync_window::tests::with_a_real_server("sftp", &home.join("synced"));
        device::remove(&home.join("synced")).unwrap();
        from_one_to_another(&home, &work);
        let failed = |name: &str| connect(&format!("{name}@FnBox")).unwrap_err().to_string();
        assert!(failed("fn-box-bare").contains("no shell"));
        assert!(failed("fn-box-stopped").contains("stopped"));
        assert!(failed("fn-box-none").contains("no container"));
        ssh::set_own(&[all, some]);
        let denied = running(Some("fnplain")).unwrap_err();
        assert!(
            denied.to_string().contains("does not let this user in"),
            "{denied}"
        );
    }

    /// The same script runs it.
    #[test]
    #[ignore = "needs a server, see scripts/live/docker/run.ps1"]
    fn a_real_container_and_server_as_root() {
        let Ok(port) = std::env::var("FERRUM_SHELL_PORT") else {
            return println!("FERRUM_SHELL_PORT is not set");
        };
        register();
        ssh::register();
        let server = |name: &str, user: &str| ferrum_core::remote::servers::Server {
            host: "127.0.0.1".into(),
            user: user.into(),
            port: port.clone(),
            ..ferrum_core::remote::servers::Server::named(name)
        };
        let known = [
            server("Ann", "ann"),
            server("Free", "free"),
            server("Nobody", "nobody2"),
        ];
        ssh::set_own(&known);
        let as_root = |name: &str| device::as_root(&device::root_at(device::Kind::Ssh, name), true);
        let reach = |name: &str| device::reach(&as_root(name));

        // sudo refuses, or asks and gets no right answer.
        ssh::know_sudo("Nobody", "none-Pass1");
        let denied = reach("Nobody").unwrap_err();
        assert!(denied.to_string().contains("root on Nobody"), "{denied}");
        ssh::know_sudo("Ann", "wrong");
        assert_eq!(reach("Ann").unwrap_err().kind(), ErrorKind::Interrupted);
        // Without a password, and with one that must not get to a command.
        reach("Free").unwrap();
        ssh::know_sudo("Free", "secret-word");
        let id = "id -u; pwd; cat; exit 3";
        assert_eq!(
            run(&as_root("Free").join("etc"), id),
            ("0\n/etc\n".into(), Some(3))
        );

        // With a password: a shell, as there is no sftp-server.
        ssh::know_sudo("Ann", "right 'Pass' $1");
        let closed = r"root\closed.txt";
        let usual = device::root_at(device::Kind::Ssh, "Ann");
        device::reach(&usual).unwrap();
        let denied = device::read(&usual.join(r"etc\shadow"), &mut |_| Ok(())).unwrap_err();
        assert_eq!(denied.kind(), ErrorKind::PermissionDenied);
        let root = as_root("Ann");
        assert!(names(&root.join("root")).contains(&"closed.txt".to_owned()));
        assert_eq!(text(&root.join(closed)), "for root");
        let (said, code) = run(&root.join("etc"), id);
        assert_eq!((said.as_str(), code), ("0\n/etc\n", Some(3)));
        put(&root.join(r"etc\by-root"), "x").unwrap();
        let rights = device::stat(&root.join(r"etc\by-root")).unwrap().unwrap();
        assert!(
            rights.attributes_text().contains("root"),
            "{}",
            rights.attributes_text()
        );
        assert_eq!(text(&usual.join(r"etc\by-root")), "x");
        let across = device::rename(&root.join(r"etc\by-root"), &usual.join(r"tmp\x"), false);
        assert!(across.is_err());

        give_away(&usual, &root);

        // With one it is SFTP.
        device::make_folder(&root.join(r"opt\lib")).unwrap();
        let program = root.join(r"opt\lib\sftp-server");
        device::rename(&root.join(r"opt\spare\sftp-server"), &program, false).unwrap();
        device::reach(&as_root("Free")).unwrap();
        ssh::forget_all(&["Ann"]);
        ssh::know_sudo("Ann", "right 'Pass' $1");
        device::reach(&root).unwrap();
        assert_eq!(text(&root.join(closed)), "for root");
        assert!(!ssh::is_by_shell(&root));
        put(&root.join(r"etc\by-sftp"), "y").unwrap();
        assert_eq!(text(&root.join(r"etc\by-sftp")), "y");
        let failed = device::delete(&root.join(r"etc\hosts"), &mut |_| true).unwrap();
        assert!(failed.iter().all(|(path, _)| device::is_as_root(path)) && !failed.is_empty());

        give_away(&usual, &root);

        assert!(!ssh::is_by_shell(&root));
        copies_there(&root);
        keeps_owners(&usual, &root);

        // Docker, which only root may ask there.
        let error = running(Some("Ann")).unwrap_err();
        assert!(needs_root(&error), "{error}");
        use_sudo("Ann", true);
        assert!(
            running(Some("Ann"))
                .unwrap()
                .iter()
                .any(|c| c.name == "fn-box-user")
        );
        let inside = super::root("fn-box-user", Some("Ann"));
        assert_eq!(connect("fn-box-user@Ann").unwrap(), inside);
        let shadow = r"etc\shadow";
        let read = |root: &Path| device::read(&root.join(shadow), &mut |_| Ok(()));
        assert_eq!(
            read(&inside).unwrap_err().kind(),
            ErrorKind::PermissionDenied
        );
        let inside = device::as_root(&inside, true);
        shells::reach(&inside).unwrap();
        read(&inside).unwrap();
        // Docker by sudo there, whose password no command gets.
        let (said, end) = run(&inside.join("tmp"), "id -u; pwd; cat; exit 3");
        assert_eq!((said.as_str(), end), ("0\n/tmp\n", Some(3)));
        // And here
        let here = device::as_root(
            &device::root_at(device::Kind::Container, "fn-box-user"),
            true,
        );
        shells::reach(&here).unwrap();
        read(&here).unwrap();
        assert_eq!(run(&here, "id -u").0, "0\n");
        // Without cp it says so, and the files go through here.
        let tmp = here.join("tmp");
        let (from, to) = (tmp.join("one"), tmp.join("two"));
        device::make_folder(&from).unwrap();
        device::make_folder(&to).unwrap();
        let hidden = run(&here, "mv /bin/cp /bin/cp.off");
        assert_eq!(hidden, (String::new(), Some(0)));
        let how = Duplicate {
            size: 1,
            modified: None,
            owner: false,
        };
        let shadow = here.join(shadow);
        let done = device::duplicate(&shadow, &tmp.join("a"), how, &mut |_| true);
        assert_eq!(done.unwrap_err().kind(), ErrorKind::Unsupported);
        let big = some_files(&from);
        assert!(job(Operation::Copy, &from, &to).is_clean());
        check_files(&to, &big);
        assert_eq!(run(&here, "mv /bin/cp.off /bin/cp").1, Some(0));
        for folder in [&from, &to] {
            device::delete(folder, &mut |_| true).unwrap();
        }
        assert_ne!(run(&device::as_root(&here, false), "id -u").0, "0\n");

        // Leaving
        use crate::remote::connected;
        let there = || {
            let all = connected::all().into_iter();
            let all = all.map(|root| connected::label(&root).0);
            Vec::from_iter(all.filter(|name| name.contains("Ann") || name.contains("@Ann")))
        };
        let inside = "fn-box-user@Ann";
        let all = ["Ann", "Ann as root", inside, &format!("{inside} as root")].map(str::to_owned);
        assert_eq!(there(), all);
        device::leave(&device::as_root(
            &super::root("fn-box-user", Some("Ann")),
            true,
        ));
        device::leave(&as_root("Ann"));
        assert_eq!(there(), ["Ann", inside]);
        assert_eq!(text(&usual.join(r"etc\by-sftp")), "y");
        device::leave(&usual);
        assert_eq!(there(), [""; 0]);
        assert!(!uses_sudo("Ann"));
        let since = std::time::Instant::now();
        let gone = device::read(&usual.join(r"etc\by-sftp"), &mut |_| Ok(())).unwrap_err();
        assert!(since.elapsed().as_secs() < 5, "{:?}", since.elapsed());
        assert_eq!(gone.kind(), ErrorKind::NotConnected);
        device::reach(&usual).unwrap();
        // The password for sudo is asked for again, and nobody is here to answer.
        assert_eq!(reach("Ann").unwrap_err().kind(), ErrorKind::Interrupted);
    }

    /// Changes who has files.
    /// What root copies belongs to root, unless told otherwise; what it moves
    /// stays whose it is.
    fn keeps_owners(usual: &Path, root: &Path) {
        let (tmp, shm) = (root.join("tmp"), root.join(r"dev\shm"));
        let home = root.join(r"home\ann");
        let whose = |path: &Path| {
            let entry = device::stat(path).unwrap().unwrap();
            entry.rights().unwrap().user.clone()
        };
        device::reach(usual).unwrap();
        let made = usual.join(r"home\ann\t");
        device::make_folder(&made).unwrap();
        put(&made.join("a"), "x").unwrap();
        // By number with SFTP, by name with a shell.
        let (admin, ann) = (&*whose(&root.join("etc")), &*whose(&home));
        let run = |operation, from: &Path, to: &Path, permissions| {
            let options = Options {
                keep: Keep {
                    permissions,
                    ..Keep::default()
                },
                ..Options::default()
            };
            let names = ["t".into()];
            let what = (from, &names[..], to);
            let run = crate::files::copy_ops::tests::run_job;
            let report = run(operation, what, true, options, Answer::Stop);
            assert!(report.is_clean(), "{report:?}");
            [whose(&to.join("t")), whose(&to.join(r"t\a"))]
        };
        assert_eq!(run(Operation::Copy, &home, &shm, false), [admin, admin]);
        assert_eq!(run(Operation::Copy, &home, &shm, true)[1], ann);
        assert!(
            device::delete(&shm.join("t"), &mut |_| true)
                .unwrap()
                .is_empty()
        );
        assert_eq!(run(Operation::Copy, &home, &shm, true), [ann, ann]);
        assert!(
            device::delete(&shm.join("t"), &mut |_| true)
                .unwrap()
                .is_empty()
        );
        assert_eq!(run(Operation::Move, &home, &shm, false), [ann, ann]);
        assert_eq!(run(Operation::Move, &shm, &tmp, false), [ann, ann]);
        assert!(
            device::delete(&tmp.join("t"), &mut |_| true)
                .unwrap()
                .is_empty()
        );
    }

    fn give_away(usual: &Path, root: &Path) {
        let etc = |name: &str| {
            let file = device::read_whole(&root.join("etc").join(name), 1 << 20, &|| true);
            servers::accounts(&file.unwrap())
        };
        let id = |all: &[(String, u32)]| all.iter().find(|a| a.0 == "ann").unwrap().1;
        let (user, group) = (id(&etc("passwd")), id(&etc("group")));
        let tree = root.join(r"tmp\it's");
        for folder in [&tree, &tree.join("sub")] {
            device::make_folder(folder).unwrap();
        }
        let files = [("a", 0o600), (r"sub\b", 0o640), (r"sub\special", 0o4755)];
        let permit = |path: &Path, modes, below| {
            let failed = device::permit(path, modes, below, &mut |_| true)?;
            failed
                .into_iter()
                .next()
                .map_or(Ok(()), |(_, error)| Err(error))
        };
        for (name, on) in files {
            put(&tree.join(name), "x").unwrap();
            let modes = Modes {
                on,
                off: 0o7777 & !on,
                ..Modes::default()
            };
            permit(&tree.join(name), modes, false).unwrap();
        }
        let of = |path: &Path| {
            let entry = device::stat(path).unwrap().unwrap();
            let rights = entry.rights().unwrap();
            // SFTP gives names only in lists.
            let mode = rights.mode & 0o7777;
            let entry = list(path.parent().unwrap())
                .into_iter()
                .find(|e| e.name() == path.file_name().unwrap());
            let rights = entry.unwrap().rights().unwrap().clone();
            (mode, rights.user, rights.group)
        };
        let is = |path: &Path, mode: u32, user: &str, group: &str| {
            assert_eq!(
                of(path),
                (mode, user.to_owned(), group.to_owned()),
                "{path:?}"
            );
        };
        // Only the group, only one file
        let modes = Modes {
            group: Some(group),
            ..Modes::default()
        };
        permit(&tree.join("a"), modes, false).unwrap();
        is(&tree.join("a"), 0o600, "root", "ann");
        permit(&tree.join(r"sub\special"), modes, false).unwrap();
        is(&tree.join(r"sub\special"), 0o4755, "root", "ann");
        // Everything, and permissions with it
        let modes = Modes {
            user: Some(user),
            group: Some(group),
            on: 0o040,
            off: 0,
        };
        permit(&tree, modes, true).unwrap();
        is(&tree, 0o755, "ann", "ann");
        is(&tree.join("a"), 0o640, "ann", "ann");
        is(&tree.join(r"sub\b"), 0o640, "ann", "ann");
        is(&tree.join(r"sub\special"), 0o4755, "ann", "ann");
        // Others may not.
        let modes = Modes {
            user: Some(0),
            ..Modes::default()
        };
        let there = usual.join(tree.strip_prefix(root).unwrap());
        permit(&there.join("a"), modes, false).unwrap_err();
        permit(&there, modes, true).unwrap_err();
        is(&tree.join(r"sub\special"), 0o4755, "ann", "ann");
        assert!(device::delete(&tree, &mut |_| true).unwrap().is_empty());
        let (free, all) = device::space(&root.join("tmp")).unwrap();
        assert!(free > 0 && free <= all);
    }

    fn list(dir: &Path) -> Vec<ferrum_core::Entry> {
        let mut found = Vec::new();
        device::enumerate(dir, &mut |entry| {
            found.push(entry);
            ControlFlow::Continue(())
        })
        .unwrap();
        found
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names = Vec::new();
        let read = device::enumerate(dir, &mut |entry| {
            names.push(entry.name().to_string_lossy().into_owned());
            ControlFlow::Continue(())
        });
        read.unwrap();
        names.sort();
        names
    }

    fn run(folder: &Path, command: &str) -> (String, Option<i32>) {
        let running = ssh::run(folder, command).unwrap();
        let mut text = Vec::new();
        loop {
            match running.said.recv().unwrap() {
                ssh::Said::Text(piece) => text.extend(piece),
                ssh::Said::End(end) => break (String::from_utf8(text).unwrap(), end.unwrap()),
            }
        }
    }

    fn commands_run_in(root: &Path) {
        let folder = root.join(r"work\it's");
        device::make_folder(&folder).unwrap();
        let command = "pwd; cat; x=\"a  b\"\necho \"$x\" 'é' 100% | cat; exit 7";
        let (said, end) = run(&folder, command);
        assert_eq!((said.as_str(), end), ("/work/it's\na  b é 100%\n", Some(7)));
        assert_eq!(run(&folder, "echo no >&2").0, "no\n");
        device::remove(&folder).unwrap();
        // Then nothing runs.
        let (said, end) = run(&folder, "echo ran");
        assert!(!said.contains("ran\n") || end != Some(0), "{said}");
        // Docker makes the folder again.
        let _ = device::remove(&folder);
    }

    fn job(operation: Operation, from: &Path, to: &Path) -> Report {
        let options = Options {
            verify: Verify::Contents,
            ..Options::default()
        };
        let names = ["t".into()];
        let what = (from, &names[..], to);
        crate::files::copy_ops::tests::run_job(operation, what, true, options, Answer::Stop)
    }

    /// A folder with a script, a private file and a large one.
    fn some_files(folder: &Path) -> Vec<u8> {
        let tree = folder.join("t");
        device::make_folder(&tree).unwrap();
        device::make_folder(&tree.join("it's @12; x")).unwrap();
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        let big: Vec<u8> = (0..5_000_000u32).flat_map(u32::to_le_bytes).collect();
        let script = tree.join(r"it's @12; x\run.sh");
        let write = |path: &Path, bytes: &[u8], on: u32| {
            let mut from = io::Cursor::new(bytes);
            device::write(path, bytes.len() as u64, Some(old), &mut from).unwrap();
            let modes = Modes {
                on,
                off: 0o7777 & !on,
                ..Modes::default()
            };
            device::permit(path, modes, false, &mut |_| true).unwrap();
        };
        write(&script, b"echo", 0o755);
        write(&tree.join("mine"), b"", 0o600);
        write(&tree.join("big"), &big, 0o644);
        big
    }

    fn check_files(folder: &Path, big: &[u8]) {
        let tree = folder.join("t");
        assert_eq!(names(&tree), ["big", "it's @12; x", "mine"]);
        assert_eq!(text(&tree.join(r"it's @12; x\run.sh")), "echo");
        assert_eq!(mode(&tree.join(r"it's @12; x\run.sh")), 0o755);
        assert_eq!(mode(&tree.join("mine")), 0o600);
        let there = device::read_whole(&tree.join("big"), 1 << 30, &|| true).unwrap();
        assert!(there == big);
        let when = device::stamp(&tree.join("big")).unwrap().modified.unwrap();
        let when = when.duration_since(SystemTime::UNIX_EPOCH).unwrap();
        assert_eq!(when.as_secs(), 1_600_000_000);
    }

    /// Copies and moves within one place, also to another disk in it.
    fn copies_there(root: &Path) {
        let (work, shm) = (root.join("work"), root.join(r"dev\shm"));
        let (from, to) = (work.join("copies"), work.join("copies").join("in"));
        for folder in [&from, &to] {
            device::make_folder(folder).unwrap();
        }
        assert!(device::on_one_disk(&from, &to).unwrap());
        assert!(!device::on_one_disk(&from, &shm).unwrap());
        let big = some_files(&from);
        for target in [&to, &shm] {
            let report = job(Operation::Copy, &from, target);
            assert!(report.is_clean() && report.done.files == 3, "{report:?}");
            check_files(target, &big);
        }
        // Over what is there, which goes back to the first disk.
        let report = job(Operation::Move, &shm, &to);
        assert!(report.is_clean() && report.done.renames == 0, "{report:?}");
        check_files(&to, &big);
        assert!(!device::exists(&shm.join("t")));
        // The server did it, and tells how far it is.
        let how = Duplicate {
            size: big.len() as u64,
            modified: None,
            owner: false,
        };
        let copy = from.join("copy");
        device::duplicate(&from.join(r"t\big"), &copy, how, &mut |_| true).unwrap();
        assert!(device::is_same(&from.join(r"t\big"), &copy, &mut |_| true).unwrap());
        assert!(!device::is_same(&from.join(r"t\mine"), &copy, &mut |_| true).unwrap());
        // It never ends by itself.
        let endless = root.join(r"dev\zero");
        let done = device::duplicate(&endless, &copy, how, &mut |_| false);
        assert_eq!(done.unwrap_err().to_string(), "Stopped.");
        let size = || device::stamp(&copy).unwrap().size;
        let before = size();
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(size(), before);
        let full = shm.join("full");
        let done = device::duplicate(&endless, &full, how, &mut |_| true);
        assert_eq!(done.unwrap_err().kind(), ErrorKind::StorageFull);
        device::remove(&full).unwrap();
        assert!(device::delete(&from, &mut |_| true).unwrap().is_empty());
    }

    /// Copies there, and moves back.
    fn synchronizes(name: &str, root: &Path) {
        let dir = root.join("work").join("synced");
        device::make_folder(&dir).unwrap();
        crate::window::sync_window::tests::with_a_real_server(name, &dir);
        // Links and special files stay, with the folder they are in.
        let (_, code) = run(
            &dir,
            "mkdir l && ln -s /etc l/etc && ln -s none l/none && mkfifo l/f",
        );
        assert_eq!(code, Some(0));
        let empty = ferrum_core::testing::temp_root().join(format!("fn-empty-{name}"));
        std::fs::create_dir_all(&empty).unwrap();
        let roots = [empty.clone(), dir.clone()];
        let mut pair = crate::window::sync_window::tests::Pair::new(roots, empty.join("m"));
        let rows = pair.compare(ferrum_core::sync::Mode::Mirror(1), false);
        let _ = std::fs::remove_dir_all(empty);
        assert_eq!(
            crate::window::sync_window::tests::lines(&rows),
            ["l: Skip", "l/etc: Skip", "l/f: Skip", "l/none: Skip"]
        );
        assert!(device::delete(&dir, &mut |_| true).unwrap().is_empty());
        assert!(id_of(root).is_none_or(|id| id.len() == 64));
        assert_eq!(id_of(root).is_some(), device::is_container(root));
    }

    /// Multi-rename, also where two names differ only in case.
    fn many_names_change(root: &Path) {
        use ferrum_core::jobs::rename::Item;
        use ferrum_core::jobs::rename_job::{self, Work};
        let dir = root.join("work").join("many");
        device::make_folder(&dir).unwrap();
        let old = ["a", "A", "c.txt", "it's"];
        for name in old {
            put(&dir.join(name), name).unwrap();
        }
        let item = |name: &str| Item {
            path: dir.join(name),
            is_folder: false,
            size: 0,
            modified: None,
        };
        let items: Vec<Item> = old.iter().map(|name| item(name)).collect();
        let new = ["A", "a", "$(id): *?.txt", "-n"];
        let new = items.iter().zip(new).map(|(i, n)| i.new_name(n.to_owned()));
        let new: Vec<String> = new.map(Result::unwrap).collect();
        let run = |work: &Work| {
            let (stop, done) = Default::default();
            let ops = crate::files::copy_ops::WindowsOps;
            let outcome = rename_job::run(work, &ops, None, &dir, &stop, &done);
            assert!(outcome.is_clean(), "{}", outcome.text());
            outcome.renamed
        };
        let renamed = run(&Work::new(items, new.clone()));
        for (old, new) in old.iter().zip(&new) {
            assert_eq!(text(&dir.join(new)), *old);
        }
        assert_eq!(names(&dir).len(), 4);
        run(&Work::undo(&renamed));
        for name in old {
            assert_eq!(text(&dir.join(name)), name);
        }
        assert_eq!(names(&dir).len(), 4);
        assert!(device::delete(&dir, &mut |_| true).unwrap().is_empty());
    }

    fn from_one_to_another(one: &Path, other: &Path) {
        let big = some_files(one);
        let report = job(Operation::Copy, one, other);
        assert!(report.is_clean() && report.done.files == 3, "{report:?}");
        check_files(other, &big);
        assert!(
            device::delete(&one.join("t"), &mut |_| true)
                .unwrap()
                .is_empty()
        );
        let report = job(Operation::Move, other, one);
        assert!(report.is_clean(), "{report:?}");
        check_files(one, &big);
        assert!(!device::exists(&other.join("t")));
        assert!(
            device::delete(&one.join("t"), &mut |_| true)
                .unwrap()
                .is_empty()
        );
    }

    fn text(path: &Path) -> String {
        let mut all = Vec::new();
        let read = device::read(path, &mut |piece| {
            all.extend_from_slice(piece);
            Ok(())
        });
        read.unwrap();
        String::from_utf8(all).unwrap()
    }

    fn put(path: &Path, text: &str) -> io::Result<()> {
        device::write(path, text.len() as u64, None, &mut io::Cursor::new(text))
    }

    fn mode(path: &Path) -> u32 {
        device::stat(path).unwrap().unwrap().rights().unwrap().mode & 0o7777
    }

    fn use_all_of_it(root: &Path) {
        let start = Instant::now();
        let name = device::name_of(root).unwrap();
        let work = root.join("work");
        assert_eq!(shells::start(root.to_path_buf()).unwrap(), work);
        // Odd names, links and permissions, made by run.ps1.
        let odd = servers::shown_name(b"new\nline");
        let mut expected = vec![
            ".hidden",
            "-n",
            "broken",
            "it's $(x)",
            "to-file",
            "to-folder",
        ];
        expected.push(&odd);
        expected.push("sub");
        expected.sort_unstable();
        assert_eq!(names(&work), expected);
        assert_eq!(text(&work.join("-n")), "dash");
        assert_eq!(text(&work.join(&odd)), "nl");
        let link = device::stat(&work.join("to-folder")).unwrap().unwrap();
        assert!(link.is_dir() && link.attributes().reparse_point);
        assert!(device::stat(&work.join("none")).unwrap().is_none());
        assert!(names(&root.join("etc")).len() > 5);

        let dir = work.join("it's new");
        device::make_folder(&dir).unwrap();
        let again = device::make_folder(&dir).unwrap_err();
        assert_eq!(again.kind(), ErrorKind::AlreadyExists);
        let a = dir.join("a 'b' $(id).txt");
        // Contents that the shell would run if they got to it.
        put(&a, "exit\nrm -rf /work\n").unwrap();
        assert_eq!(text(&a), "exit\nrm -rf /work\n");
        assert_eq!(put(&a, "x").unwrap_err().kind(), ErrorKind::AlreadyExists);
        put(&dir.join("empty"), "").unwrap();
        assert_eq!(text(&dir.join("empty")), "");
        let when = SystemTime::UNIX_EPOCH + Duration::from_secs(1_709_210_096);
        device::set_modified(&a, when).unwrap();
        assert_eq!(device::stamp(&a).unwrap().modified, Some(when));

        // Large, and with bytes of all kinds.
        let size = 60_000_000u32;
        let big: Vec<u8> = (0..size).map(|i| (i / 251) as u8 ^ i as u8).collect();
        let timed = Instant::now();
        let mut from = io::Cursor::new(&big);
        device::write(&dir.join("big"), size.into(), Some(when), &mut from).unwrap();
        let up = timed.elapsed();
        let (mut at, timed) = (1000, Instant::now());
        let mut same = |piece: &[u8]| {
            assert!(piece == &big[at..at + piece.len()]);
            at += piece.len();
            Ok(())
        };
        device::read_from(&dir.join("big"), 1000, &mut same).unwrap();
        assert_eq!(at, big.len());
        assert_eq!(
            device::stamp(&dir.join("big")).unwrap().modified,
            Some(when)
        );
        let speed = |time: Duration| 60.0 / time.as_secs_f64();
        println!(
            "{name}: up {:.0} MB/s, down {:.0} MB/s",
            speed(up),
            speed(timed.elapsed())
        );

        // One that breaks off leaves nothing, and does no harm.
        struct Short(io::Cursor<Vec<u8>>);
        impl io::Read for Short {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                match self.0.read(buffer)? {
                    0 => Err(io::Error::new(ErrorKind::Interrupted, "Stopped.")),
                    count => Ok(count),
                }
            }
        }
        impl io::Seek for Short {
            fn seek(&mut self, to: io::SeekFrom) -> io::Result<u64> {
                self.0.seek(to)
            }
        }
        let mut short = Short(io::Cursor::new(b"\ntouch /work/oops\n".repeat(9000)));
        let stopped = device::write(&dir.join("half"), 1 << 20, None, &mut short).unwrap_err();
        assert_eq!(stopped.kind(), ErrorKind::Interrupted);
        assert!(!device::exists(&dir.join("half")) && !device::exists(&work.join("oops")));

        // Permissions, renaming and replacing
        device::permit(
            &a,
            Modes {
                on: 0o4700,
                off: 0o077,
                ..Modes::default()
            },
            false,
            &mut |_| true,
        )
        .unwrap();
        assert_eq!(mode(&a), 0o4700);
        let mut read = io::Cursor::new("new");
        read.set_position(3);
        device::rewrite(&a, 3, &mut read).unwrap();
        assert_eq!((text(&a).as_str(), mode(&a)), ("new", 0o4700));
        put(&dir.join("b"), "other").unwrap();
        let taken = device::rename(&dir.join("b"), &a, false).unwrap_err();
        assert_eq!(taken.kind(), ErrorKind::AlreadyExists);
        device::rename(&dir.join("b"), &a, true).unwrap();
        assert_eq!((text(&a).as_str(), mode(&a)), ("other", 0o4700));
        device::rename(&a, &work.join("moved"), false).unwrap();
        assert_eq!(text(&work.join("moved")), "other");
        // A link stays one, and a file that Docker put in stays in place.
        put(&dir.join("c"), "through").unwrap();
        device::rename(&dir.join("c"), &work.join("to-file"), true).unwrap();
        assert_eq!(text(&work.join("-n")), "through");
        put(&dir.join("d"), "127.0.0.1 localhost\n").unwrap();
        let hosts = root.join(r"etc\hosts");
        device::rename(&dir.join("d"), &hosts, true).unwrap();
        assert_eq!(text(&hosts), "127.0.0.1 localhost\n");
        assert!(!device::exists(&dir.join("d")));
        let private = dir.join("private");
        device::write_private(&private, 1, &mut io::Cursor::new("p")).unwrap();
        assert_eq!(mode(&private), 0o600);
        put(&dir.join("plain"), "p").unwrap();
        device::permit(
            &dir,
            Modes {
                on: 0o755,
                off: 0o022,
                ..Modes::default()
            },
            true,
            &mut |_| true,
        )
        .unwrap();
        assert_eq!((mode(&dir), mode(&dir.join("plain"))), (0o755, 0o644));

        // Deleting a link leaves what it leads to.
        assert!(device::remove(&dir).is_err());
        device::delete(&work.join("to-folder"), &mut |_| true).unwrap();
        assert_eq!(names(&work.join("sub")), ["deep.txt"]);
        assert!(device::delete(&dir, &mut |_| true).unwrap().is_empty());
        assert!(!device::exists(&dir));
        device::remove(&work.join("moved")).unwrap();
        let gone = device::remove(&work.join("moved")).unwrap_err();
        assert_eq!(gone.kind(), ErrorKind::NotFound);
        let (free, all) = device::space(&work).unwrap();
        assert!(free > 0 && free <= all);

        // Many small files
        let timed = Instant::now();
        let many = work.join("many");
        device::make_folder(&many).unwrap();
        for i in 0..100 {
            put(&many.join(format!("{i}")), "small").unwrap();
        }
        assert_eq!(names(&many).len(), 100);
        println!(
            "{name}: 100 small files in {:?}, all in {:?}",
            timed.elapsed(),
            start.elapsed()
        );
        device::delete(&many, &mut |_| true).unwrap();
    }

    fn someone_without_rights() {
        let root = device::root_at(device::Kind::Container, "fn-box-user");
        let denied = put(&root.join(r"etc\x"), "x").unwrap_err();
        assert_eq!(denied.kind(), ErrorKind::PermissionDenied);
        let denied = device::read(&root.join(r"etc\shadow"), &mut |_| Ok(())).unwrap_err();
        assert_eq!(denied.kind(), ErrorKind::PermissionDenied);
        let denied = device::enumerate(&root.join("root"), &mut |_| ControlFlow::Continue(()));
        assert_eq!(denied.unwrap_err().kind(), ErrorKind::PermissionDenied);
        let failed = device::delete(&root.join(r"etc\ssl"), &mut |_| true).unwrap();
        assert!(!failed.is_empty() && failed[0].1.kind() == ErrorKind::PermissionDenied);
    }

    fn a_full_disk() {
        let file = device::root_at(device::Kind::Container, "fn-box-user").join(r"tiny\big");
        let bytes = b"\ntouch /tmp/oops\n".repeat(400_000);
        let mut from = io::Cursor::new(&bytes);
        let full = device::write(&file, bytes.len() as u64, None, &mut from).unwrap_err();
        assert_eq!(full.kind(), ErrorKind::StorageFull, "{full}");
        assert!(!device::exists(&file));
        let oops = device::root_at(device::Kind::Container, "fn-box-user").join(r"tmp\oops");
        assert!(!device::exists(&oops));
    }
}
