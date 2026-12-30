use std::env;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ControlKind {
    WordOrSwitch,
    Phrase,
}

impl ControlKind {
    pub fn as_line(self) -> &'static str {
        match self {
            Self::WordOrSwitch => "convert-word-or-switch-layout\n",
            Self::Phrase => "convert-phrase\n",
        }
    }
}

pub fn parse_request(line: &str) -> Option<ControlKind> {
    match line.trim() {
        "convert-word-or-switch-layout" => Some(ControlKind::WordOrSwitch),
        "convert-phrase" => Some(ControlKind::Phrase),
        _ => None,
    }
}

pub fn socket_path() -> PathBuf {
    if let Ok(path) = env::var("NIRI_PUNTO_SOCKET") {
        return PathBuf::from(path);
    }
    if let Ok(dir) = env::var("XDG_RUNTIME_DIR") {
        return Path::new(&dir).join("niri-punto.sock");
    }
    env::temp_dir().join("niri-punto.sock")
}

pub fn is_live(path: &Path) -> bool {
    UnixStream::connect(path).is_ok()
}

pub fn bind(path: &Path) -> io::Result<UnixListener> {
    if is_live(path) {
        return Err(already_running(path));
    }
    if path.exists() {
        std::fs::remove_file(path)?;
    }
    match UnixListener::bind(path) {
        Ok(listener) => Ok(listener),
        Err(error) if error.kind() == io::ErrorKind::AddrInUse => Err(already_running(path)),
        Err(error) => Err(error),
    }
}

fn already_running(path: &Path) -> io::Error {
    io::Error::other(format!(
        "niri-punto is already running (control socket {} is live); \
         not starting a second daemon",
        path.display()
    ))
}

pub fn send(path: &Path, kind: ControlKind) -> io::Result<String> {
    let stream = UnixStream::connect(path).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("no running daemon at {}: {error}", path.display()),
        )
    })?;
    let mut stream = stream;
    stream.write_all(kind.as_line().as_bytes())?;
    let mut reply = String::new();
    BufReader::new(&stream).read_line(&mut reply)?;
    Ok(reply.trim_end().to_string())
}

pub struct ControlRequest {
    pub kind: ControlKind,
    pub reply: Sender<String>,
}

fn read_request_line(stream: &UnixStream) -> Option<String> {
    let mut line = String::new();
    match BufReader::new(stream).read_line(&mut line) {
        Ok(0) => None,
        Ok(_) => Some(line),
        Err(_) => None,
    }
}

fn write_reply(stream: &UnixStream, message: &str) {
    let mut stream = stream;
    let _ = writeln!(stream, "{message}");
}

pub fn serve_one(stream: UnixStream, requests: &Sender<ControlRequest>) -> bool {
    let Some(line) = read_request_line(&stream) else {
        return false;
    };
    let Some(kind) = parse_request(&line) else {
        write_reply(&stream, &format!("err unknown command: {}", line.trim()));
        return true;
    };
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    if requests.send(ControlRequest { kind, reply: tx }).is_err() {
        write_reply(&stream, "err daemon is shutting down");
        return true;
    }
    match rx.recv() {
        Ok(answer) => write_reply(&stream, &answer),
        Err(_) => write_reply(&stream, "err daemon is shutting down"),
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream as PairStream;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    #[test]
    fn known_commands_parse_with_or_without_newline() {
        assert_eq!(
            parse_request("convert-word-or-switch-layout"),
            Some(ControlKind::WordOrSwitch)
        );
        assert_eq!(
            parse_request("convert-word-or-switch-layout\n"),
            Some(ControlKind::WordOrSwitch)
        );
        assert_eq!(parse_request("convert-phrase"), Some(ControlKind::Phrase));
        assert_eq!(parse_request("convert-phrase\n"), Some(ControlKind::Phrase));
        assert_eq!(parse_request("convert-selection\n"), None);
    }

    #[test]
    fn unknown_commands_are_rejected() {
        assert_eq!(parse_request(""), None);
        assert_eq!(parse_request("convert-word"), None);
        assert_eq!(parse_request("convert-word-or-switch-layout extra"), None);
        assert_eq!(parse_request("CONVERT-WORD-OR-SWITCH"), None);
        assert_eq!(parse_request("doctor"), None);
    }

    #[test]
    fn request_lines_roundtrip_through_parse() {
        for kind in [ControlKind::WordOrSwitch, ControlKind::Phrase] {
            assert_eq!(parse_request(kind.as_line()), Some(kind));
        }
    }

    #[test]
    fn socket_path_override_wins_for_tests() {
        let _env = crate::test_env::lock();
        let prior = env::var_os("NIRI_PUNTO_SOCKET");
        unsafe {
            env::set_var("NIRI_PUNTO_SOCKET", "/tmp/niri-punto-test-override.sock");
        }
        assert_eq!(
            socket_path(),
            PathBuf::from("/tmp/niri-punto-test-override.sock")
        );
        crate::test_env::restore("NIRI_PUNTO_SOCKET", prior);
    }

    #[test]
    fn socket_path_falls_back_to_runtime_and_tmp_dirs() {
        let _env = crate::test_env::lock();
        let prior_socket = env::var_os("NIRI_PUNTO_SOCKET");
        let prior_runtime = env::var_os("XDG_RUNTIME_DIR");
        unsafe {
            env::remove_var("NIRI_PUNTO_SOCKET");
            env::set_var("XDG_RUNTIME_DIR", "/run/user/1000");
        }
        assert_eq!(
            socket_path(),
            PathBuf::from("/run/user/1000/niri-punto.sock")
        );
        unsafe {
            env::remove_var("XDG_RUNTIME_DIR");
        }
        assert_eq!(socket_path(), env::temp_dir().join("niri-punto.sock"));
        crate::test_env::restore("NIRI_PUNTO_SOCKET", prior_socket);
        crate::test_env::restore("XDG_RUNTIME_DIR", prior_runtime);
    }

    #[test]
    fn eof_yields_no_request() {
        let (client, server) = PairStream::pair().unwrap();
        drop(client);
        assert!(!serve_one(server, &channel::<ControlRequest>().0));
    }

    #[test]
    fn dropped_queue_reports_shutdown_to_client() {
        let (client, server) = PairStream::pair().unwrap();
        let (tx, _rx) = channel::<ControlRequest>();
        drop(_rx);
        let thread = std::thread::spawn(move || serve_one(server, &tx));
        let mut client = client;
        client
            .write_all(b"convert-word-or-switch-layout\n")
            .unwrap();
        assert_eq!(recv_line(&client), "err daemon is shutting down");
        thread.join().unwrap();
    }

    #[test]
    fn dropped_answer_reports_shutdown_to_client() {
        let (client, server) = PairStream::pair().unwrap();
        let (tx, rx) = channel::<ControlRequest>();
        let thread = std::thread::spawn(move || serve_one(server, &tx));
        let mut client = client;
        client
            .write_all(b"convert-word-or-switch-layout\n")
            .unwrap();
        let request = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        drop(request.reply);
        assert_eq!(recv_line(&client), "err daemon is shutting down");
        thread.join().unwrap();
    }

    #[test]
    fn already_running_names_the_socket() {
        let error = already_running(Path::new("/tmp/niri-punto-test.sock"));
        assert!(error.to_string().contains("/tmp/niri-punto-test.sock"));
        assert!(error.to_string().contains("already running"));
    }

    fn test_socket(name: &str) -> PathBuf {
        env::temp_dir().join(format!(
            "niri-punto-test-{}-{}.sock",
            name,
            std::process::id()
        ))
    }

    fn recv_line(stream: &PairStream) -> String {
        let mut line = String::new();
        BufReader::new(stream)
            .read_line(&mut line)
            .expect("reply arrives");
        line.trim_end().to_string()
    }

    #[test]
    fn word_or_switch_request_is_forwarded_and_answer_relayed() {
        let (client, server) = PairStream::pair().unwrap();
        let (tx, rx) = channel::<ControlRequest>();
        let thread = std::thread::spawn(move || serve_one(server, &tx));

        let mut client = client;
        client
            .write_all(b"convert-word-or-switch-layout\n")
            .unwrap();
        let request = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(request.kind, ControlKind::WordOrSwitch);
        request
            .reply
            .send("ok erase 6 then replay".to_string())
            .unwrap();
        assert_eq!(recv_line(&client), "ok erase 6 then replay");
        thread.join().unwrap();
    }

    #[test]
    fn removed_selection_command_is_unknown() {
        let (client, server) = PairStream::pair().unwrap();
        let (tx, _rx) = channel::<ControlRequest>();
        let thread = std::thread::spawn(move || serve_one(server, &tx));

        let mut client = client;
        client.write_all(b"convert-selection\n").unwrap();
        let reply = recv_line(&client);
        assert!(reply.starts_with("err unknown command"), "{reply}");
        thread.join().unwrap();
    }

    #[test]
    fn unknown_command_gets_an_error_line() {
        let (client, server) = PairStream::pair().unwrap();
        let (tx, _rx) = channel::<ControlRequest>();
        let thread = std::thread::spawn(move || serve_one(server, &tx));

        let mut client = client;
        client.write_all(b"doctor\n").unwrap();
        let reply = recv_line(&client);
        assert!(reply.starts_with("err unknown command"), "{reply}");
        thread.join().unwrap();
    }

    #[test]
    fn bind_is_live_and_send_roundtrip() {
        let path = test_socket("live");
        let _ = std::fs::remove_file(&path);
        assert!(!is_live(&path));

        let listener = bind(&path).unwrap();
        assert!(is_live(&path));
        assert!(bind(&path).is_err());

        let (tx, rx) = channel::<ControlRequest>();
        let thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                if serve_one(stream, &tx) {
                    break;
                }
            }
        });
        let relay = std::thread::spawn(move || {
            let request = rx.recv_timeout(Duration::from_secs(5)).unwrap();
            request.reply.send("ok converted".to_string()).unwrap();
        });
        assert_eq!(
            send(&path, ControlKind::WordOrSwitch).unwrap(),
            "ok converted"
        );
        relay.join().unwrap();
        thread.join().unwrap();

        let missing = test_socket("missing-10");
        assert!(send(&missing, ControlKind::WordOrSwitch).is_err());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn stale_socket_file_is_reclaimed() {
        let path = test_socket("stale");
        let _ = std::fs::remove_file(&path);
        std::fs::write(&path, "stale").unwrap();
        assert!(!is_live(&path));
        let listener = bind(&path).unwrap();
        assert!(is_live(&path));
        drop(listener);
        let _ = std::fs::remove_file(&path);
    }
}
