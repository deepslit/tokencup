use super::*;

#[test]
fn restart_backoff_clock_and_switch() {
    let mut s = Schedule::default();
    let delay = |n: i64| Some(Duration::from_millis(n as u64));
    assert_eq!(s.wait(0, 0, true), delay(60_000));
    s.attempt = Some(100);
    s.jitter = 500;
    let mut s: Schedule = serde_json::from_value(serde_json::to_value(s).unwrap()).unwrap();
    assert_eq!(s.wait(200, 200, true), delay(HOUR));
    assert_eq!(s.wait(24 * HOUR + 100, 200, true), delay(500));
    assert_eq!(s.wait(90, 90, true), delay(60000));
    assert_eq!(s.wait(48 * HOUR, 90, false), None);
    assert_eq!(s.wait(48 * HOUR, 90, true), delay(0));
    let restart = 48 * HOUR;
    assert_eq!(s.wait(restart, restart, true), delay(60_000));
    assert_eq!(s.wait(restart + 59_999, restart, true), delay(1));
    assert_eq!(s.wait(restart + 60_000, restart, true), delay(0));
    for (n, hours) in [(1, 1), (2, 4), (3, 24), (4, 24)] {
        s.failures = n;
        s.jitter = 0;
        assert_eq!(s.wait(hours * HOUR, 0, true), delay(100));
    }
}

#[test]
fn eligibility_skip_and_throttle() {
    assert!(!can_install(true, true, true, false, false));
    assert!(!can_install(true, false, false, false, true));
    assert!(!can_install(false, true, false, false, false));
    assert!(!can_install(false, false, false, false, false));
    assert!(can_install(false, true, true, false, false));
    assert!(can_install(false, false, false, true, false));
    assert!(can_install(false, false, false, false, true));
    for (exe, ok) in [
        ("/Applications/Tokencup.app/Contents/MacOS/tokencup", true),
        (
            "/Users/test/Apps/Tokencup.app/Contents/MacOS/tokencup",
            true,
        ),
        (
            "/private/var/folders/x/AppTranslocation/1234/d/Tokencup.app/Contents/MacOS/tokencup",
            false,
        ),
        ("/usr/local/bin/tokencup", false),
        ("/Applications/Tokencup/Contents/MacOS/tokencup", false),
        (
            "/Applications/Tokencup.app/Contents/Resources/tokencup",
            false,
        ),
        ("tokencup", false),
    ] {
        assert_eq!(replaceable_bundle(std::path::Path::new(exe)), ok, "{exe}");
    }
    assert_eq!(progress(Duration::from_millis(199), 10, Some(20)), None);
    assert_eq!(
        progress(Duration::from_millis(200), 10, Some(20)),
        Some(Some(0.5))
    );
    assert_eq!(progress(Duration::from_secs(1), 10, None), Some(None));
    let mut s = Schedule {
        offer: Some(Offer {
            version: "2.0.0".into(),
            notes: BTreeMap::new(),
            published: None,
        }),
        ..Default::default()
    };
    assert!(s.found(s.offer.clone(), 1));
    assert!(!s.found(s.offer.clone(), 2));
    assert_eq!(s.skip("1.0.0".into()), Err(Error::Invalid));
    assert!(s.skip("2.0.0".into()).is_ok());
    assert!(s.status(true, true).skipped);
    assert!(!s.found(s.offer.clone(), 3));
    let next = Offer {
        version: "3.0.0".into(),
        notes: BTreeMap::new(),
        published: None,
    };
    assert!(s.found(Some(next), 4));
    let old = Offer {
        version: "2.0.0".into(),
        notes: BTreeMap::new(),
        published: None,
    };
    assert!(s.lags(None) && s.lags(Some(&old)));
    assert!(!s.lags(s.offer.as_ref()));
    assert!(!Schedule::default().lags(None) && !Schedule::default().lags(Some(&old)));
    assert!(!s.status(true, true).skipped);
    assert_eq!(s.status(false, true).state, Phase::Unavailable);
}

#[test]
fn in_memory_read_budget() {
    let (tx, _) = mpsc::channel();
    let mut status = Schedule::default().status(true, true);
    status.notes = Some(BTreeMap::from([("en".into(), "x".repeat(20480))]));
    let updates = Updates {
        status: RwLock::new(status),
        tx,
        busy: false.into(),
        enabled: true.into(),
        zh: false.into(),
        stopped: false.into(),
        sites: Mutex::default(),
    };
    let start = Instant::now();
    for _ in 0..10000 {
        let _ = std::hint::black_box(updates.read());
    }
    let avg = start.elapsed() / 10000;
    eprintln!("Average update status read (20 KiB): {avg:?}");
    assert!(avg < Duration::from_millis(1));
}

#[test]
fn release_page_follows_the_last_answer() {
    let mut s = Sites::default();
    assert_eq!((s.page(false), s.page(true)), (GITHUB, GITHUB));
    s.fail(GITHUB);
    assert_eq!((s.page(false), s.page(true)), (GITHUB, GITEE));
    s.answer(GITEE);
    assert_eq!((s.page(false), s.page(true)), (GITEE, GITEE));
    s.fail(GITEE);
    s.answer(GITHUB);
    assert_eq!((s.page(false), s.page(true)), (GITHUB, GITHUB));
    s.preferred = GITEE;
    assert_eq!(s.order(2), [GITEE, GITHUB]);
    assert_eq!(Sites::default().order(2), [GITHUB, GITEE]);
    assert_eq!(open_page(PAGES.len()), Err(Error::Invalid));
}

/// Two local sites with a throwaway key, used through the real plugin.
#[cfg(debug_assertions)]
mod loopback {
    use super::*;
    use base64::{prelude::BASE64_STANDARD as B64, Engine};
    use ring::signature::{Ed25519KeyPair, KeyPair};
    use serde_json::json;
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::{TcpListener, TcpStream},
        sync::{Arc, LazyLock},
    };
    use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};

    const VERSION: &str = "99.0.0";
    const BYTES: &[u8] = b"inert update test fixture";
    static KEY: LazyLock<Ed25519KeyPair> = LazyLock::new(make_key);

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Site {
        Good,
        Refused,
        Status(u16),
        Silent,
        NotJson,
        Offers(&'static str),
        InstallerStatus(u16),
        Tampered,
        Stalled,
        Slow,
        /// A manifest with every platform of a 0.1.3 release.
        AllPlatforms,
    }
    use Site::*;

    const TEST: Limits = Limits {
        check_connect: Duration::from_secs(3),
        check: Duration::from_secs(3),
        connect: Duration::from_secs(3),
        read: Duration::from_millis(1500),
        slow: Duration::from_millis(400),
        slow_bytes: BYTES.len() as u64,
        newer,
    };

    fn make_key() -> Ed25519KeyPair {
        let seed = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
        Ed25519KeyPair::from_pkcs8(seed.as_ref()).unwrap()
    }

    fn packet(data: &[u8]) -> String {
        B64.encode([b"Ed12345678".as_slice(), data].concat())
    }

    fn public(key: &Ed25519KeyPair) -> String {
        B64.encode(format!(
            "untrusted comment: test\n{}\n",
            packet(key.public_key().as_ref())
        ))
    }

    fn signature() -> String {
        let signature = KEY.sign(BYTES);
        let comment = format!("timestamp:1\tfile:test\tversion:{VERSION}");
        let global = KEY.sign(&[signature.as_ref(), comment.as_bytes()].concat());
        B64.encode(format!(
            "untrusted comment: test\n{}\ntrusted comment: {comment}\n{}\n",
            packet(signature.as_ref()),
            B64.encode(global)
        ))
    }

    /// The requested paths, in order.
    type Seen = Arc<Mutex<Vec<String>>>;

    struct Server {
        url: String,
        seen: Seen,
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Server {
        fn start(site: Site) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let url = format!("http://{address}");
            let (seen, stop) = (Seen::default(), Arc::new(AtomicBool::new(false)));
            let thread = (site != Refused).then(|| {
                let (url, seen, stop) = (url.clone(), seen.clone(), stop.clone());
                std::thread::spawn(move || {
                    for stream in listener.incoming() {
                        if stop.load(Ordering::Acquire) {
                            return;
                        }
                        // A client that gives up closes the connection.
                        let _ = answer(site, &url, &seen, stream.unwrap());
                    }
                })
            });
            Self {
                url,
                seen,
                stop,
                thread,
            }
        }
        fn requests(&self) -> Vec<String> {
            std::mem::take(&mut self.seen.lock().unwrap())
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(thread) = self.thread.take() {
                let _ = TcpStream::connect(self.url.trim_start_matches("http://"));
                // A panic in the server is a failed header check.
                if thread.join().is_err() && !std::thread::panicking() {
                    panic!("server failed");
                }
            }
        }
    }

    fn answer(site: Site, url: &str, seen: &Seen, mut stream: TcpStream) -> std::io::Result<()> {
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        let headers = BufReader::new(&stream)
            .lines()
            .map_while(|s| s.ok().filter(|l| !l.is_empty()))
            .collect::<Vec<_>>();
        let path = headers[0].split(' ').nth(1).unwrap().to_string();
        let lower = headers.join("\n").to_lowercase();
        assert!(lower.contains("user-agent: tokencup-updater"));
        assert!(!lower.contains("cookie:"));
        let manifest = path == "/latest.json";
        seen.lock().unwrap().push(path);
        let body = match site {
            NotJson => b"<html>sign in to the network</html>".to_vec(),
            Tampered if !manifest => b"bad".to_vec(),
            _ if !manifest => BYTES.to_vec(),
            _ => {
                let mut platforms = json!({"windows-x86_64": {"url": format!("{url}/test.exe"), "signature": signature()}});
                if site == AllPlatforms {
                    // Other platforms' files, which a Windows copy must never fetch.
                    for key in ["darwin-aarch64", "darwin-x86_64", "linux-x86_64"] {
                        platforms[key] = json!({"url": format!("{url}/{key}.bin"), "signature": "not for windows"});
                    }
                }
                json!({
                    "version": if let Offers(version) = site { version } else { VERSION },
                    "notesByLanguage": {"en": "First", "zh-CN": "第一版"},
                    "platforms": platforms
                })
                .to_string()
                .into_bytes()
            }
        };
        let status = match site {
            Status(status) => status,
            InstallerStatus(status) if !manifest => status,
            _ => 200,
        };
        if site == Silent {
            return stream.read(&mut [0]).map(drop);
        }
        write!(
            stream,
            "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )?;
        if !manifest && matches!(site, Stalled | Slow) {
            let (start, rest) = body.split_at(body.len() / 2);
            stream.write_all(start)?;
            if site == Stalled {
                return stream.read(&mut [0]).map(drop);
            }
            std::thread::sleep(TEST.slow * 2);
            return stream.write_all(rest);
        }
        stream.write_all(&body)
    }

    fn app(endpoints: &[String], pubkey: &str) -> tauri::App<MockRuntime> {
        let mut ctx = mock_context(noop_assets());
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../../tauri.conf.json")).unwrap();
        let mut plugin = config["plugins"]["updater"].clone();
        assert_eq!(plugin["endpoints"].as_array().unwrap().len(), PAGES.len());
        plugin["endpoints"] = json!(endpoints);
        plugin["pubkey"] = json!(pubkey);
        plugin["dangerousInsecureTransportProtocol"] = json!(true);
        ctx.config_mut().plugins.0.insert("updater".into(), plugin);
        mock_builder()
            .plugin(tauri_plugin_updater::Builder::new().build())
            .build(ctx)
            .unwrap()
    }

    struct Run {
        servers: Vec<Server>,
        app: tauri::App<MockRuntime>,
        sites: Sites,
    }

    impl Run {
        fn new(sites: &[Site]) -> Self {
            let servers: Vec<_> = sites.iter().map(|&site| Server::start(site)).collect();
            let endpoints: Vec<_> = servers
                .iter()
                .map(|s| format!("{}/latest.json", s.url))
                .collect();
            Self {
                app: app(&endpoints, &public(&KEY)),
                servers,
                sites: Sites::default(),
            }
        }
        fn check(&mut self) -> Result<Option<Update>> {
            tauri::async_runtime::block_on(check(self.app.handle(), &mut self.sites, TEST))
        }
        /// The site that delivered the installer, and how often progress began.
        fn install(&mut self, limits: Limits) -> (Result<usize>, usize) {
            let mut started = 0;
            let result = tauri::async_runtime::block_on(obtain(
                self.app.handle(),
                &mut self.sites,
                limits,
                VERSION,
                |value| started += usize::from(value == Some(0.)),
            ));
            let site = result.map(|(update, data)| {
                assert_eq!(data, BYTES);
                let url = update.download_url.as_str();
                self.servers
                    .iter()
                    .position(|s| url.starts_with(&s.url))
                    .unwrap()
            });
            (site, started)
        }
        fn requests(&self, site: usize) -> Vec<String> {
            self.servers[site].requests()
        }
    }

    #[test]
    fn one_site_is_checked_and_verified() {
        for (site, expected) in [
            (Good, Ok(0)),
            (Tampered, Err(Error::Signature)),
            (Stalled, Err(Error::Network)),
            (Slow, Ok(0)),
        ] {
            let mut run = Run::new(&[site]);
            let update = run.check().unwrap().unwrap();
            assert_eq!(update.timeout, None);
            let offer = offer(&update);
            assert_eq!(offer.notes["en"], "First");
            assert_eq!(offer.notes["zh-CN"], "第一版");
            let started = Instant::now();
            assert_eq!(run.install(TEST), (expected, 1), "{site:?}");
            assert!(started.elapsed() < Duration::from_secs(5));
        }
        let mut run = Run::new(&[Offers("0.0.0")]);
        assert!(run.check().unwrap().is_none());
        // Signed for VERSION but offered as a newer one.
        let mut run = Run::new(&[Offers("99.0.1")]);
        let update = run.check().unwrap().unwrap();
        let wrong = tauri::async_runtime::block_on(transfer(&update, TEST, true, &mut |_| {}));
        assert_eq!(wrong, Err(Error::Signature));
        let mut run = Run::new(&[Good]);
        run.app = app(
            &[format!("{}/latest.json", run.servers[0].url)],
            &public(&make_key()),
        );
        assert_eq!(run.install(TEST).0, Err(Error::Signature));
    }

    #[test]
    fn second_site_answers_when_the_first_manifest_fails() {
        for first in [Refused, Status(500), Status(404), Silent, NotJson] {
            let mut run = Run::new(&[first, Good]);
            assert_eq!(run.check().unwrap().unwrap().version, VERSION, "{first:?}");
            assert_eq!((run.sites.preferred, run.sites.page(true)), (GITEE, GITEE));
            run.requests(0);
            // The same run stays with the second site.
            assert_eq!(run.install(TEST), (Ok(GITEE), 1));
            assert_eq!(run.requests(0).len(), 0);
            // After a restart the first one is asked again.
            run.sites = Sites::default();
            assert_eq!(run.install(TEST), (Ok(GITEE), 2), "{first:?}");
            assert_eq!(run.requests(0).len(), usize::from(first != Refused));
        }
    }

    #[test]
    fn second_site_delivers_when_the_first_installer_fails() {
        for first in [
            InstallerStatus(404),
            InstallerStatus(500),
            Tampered,
            Stalled,
            Slow,
        ] {
            let mut run = Run::new(&[first, Good]);
            assert!(run.check().unwrap().is_some());
            assert_eq!(run.sites, Sites::default());
            assert_eq!(run.requests(1).len(), 0);
            let started = Instant::now();
            assert_eq!(run.install(TEST), (Ok(GITEE), 2), "{first:?}");
            eprintln!("{first:?}: second site after {:?}", started.elapsed());
        }
        // Slow, but above the limit: keep what is already loaded.
        let mut run = Run::new(&[Slow, Good]);
        let enough = Limits {
            slow_bytes: 1,
            ..TEST
        };
        assert_eq!(run.install(enough), (Ok(GITHUB), 1));
        assert_eq!(run.requests(1).len(), 0);
        // The last site has no speed limit.
        assert_eq!(Run::new(&[Status(500), Slow]).install(TEST), (Ok(GITEE), 2));
    }

    /// Released 0.1.x builds run this code with this plugin version: a
    /// manifest that also names macOS and Linux files changes nothing for them.
    #[test]
    fn windows_copies_take_their_entry_from_a_manifest_for_every_platform() {
        let mut run = Run::new(&[AllPlatforms]);
        let update = run.check().unwrap().unwrap();
        assert!(update.download_url.as_str().ends_with("/test.exe"));
        assert_eq!(update.signature, signature());
        assert_eq!(offer(&update).notes["zh-CN"], "第一版");
        assert_eq!(run.install(TEST), (Ok(GITHUB), 1));
        assert_eq!(
            run.requests(0),
            ["/latest.json", "/latest.json", "/test.exe"]
        );
    }

    #[test]
    fn a_working_first_site_is_the_only_one_contacted() {
        let mut run = Run::new(&[Good, Good]);
        assert!(run.check().unwrap().is_some());
        assert_eq!(run.install(TEST), (Ok(GITHUB), 1));
        assert_eq!(
            run.requests(0),
            ["/latest.json", "/latest.json", "/test.exe"]
        );
        assert_eq!(run.requests(1).len(), 0);
        // An answer without news is an answer.
        let mut run = Run::new(&[Offers("0.0.0"), Good]);
        assert!(run.check().unwrap().is_none());
        assert_eq!(run.requests(1).len(), 0);
    }

    #[test]
    fn another_version_is_never_downloaded() {
        for (first, second, error) in [
            (Status(500), Offers("98.0.0"), Error::Invalid),
            (Status(500), Offers("99.0.1"), Error::Invalid),
            (Tampered, Offers("98.0.0"), Error::Signature),
            (Offers("99.0.1"), Good, Error::Invalid),
        ] {
            let mut run = Run::new(&[first, second]);
            assert_eq!(run.install(TEST).0, Err(error), "{first:?} {second:?}");
            assert!(!run.requests(1).contains(&"/test.exe".into()));
        }
    }

    #[test]
    fn both_sites_failing_reports_one_error() {
        for (first, second, error) in [
            (Refused, Status(500), Error::Network),
            (Status(404), Refused, Error::Network),
            (Tampered, Status(500), Error::Signature),
            (Status(500), Tampered, Error::Signature),
        ] {
            let mut run = Run::new(&[first, second]);
            assert_eq!(run.install(TEST).0, Err(error), "{first:?} {second:?}");
        }
        let mut run = Run::new(&[Status(500), Status(404)]);
        assert_eq!(run.check().err(), Some(Error::Network));
        assert_eq!(run.install(TEST).0, Err(Error::Network));
        for site in 0..2 {
            assert!(!run.requests(site).contains(&"/test.exe".into()));
        }
    }

    /// Real network, run by hand:
    /// TOKENCUP_LIVE_GITHUB and TOKENCUP_LIVE_GITEE are manifest URLs,
    /// TOKENCUP_LIVE_PUBKEY the `pubkey` value of tauri.conf.json.
    /// Downloads and verifies, never installs.
    #[test]
    #[ignore = "uses the real network"]
    fn live_sources() {
        let env = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("set {name}"));
        let pubkey = env("TOKENCUP_LIVE_PUBKEY");
        let limits = Limits {
            newer: |_| true,
            ..LIMITS
        };
        let urls = ["TOKENCUP_LIVE_GITHUB", "TOKENCUP_LIVE_GITEE"].map(env);
        // Each site alone, then both as in the app. Only the last one has to work.
        let mut failed = false;
        for (name, sites) in [
            ("GitHub", &urls[..1]),
            ("Gitee", &urls[1..]),
            ("both", &urls[..]),
        ] {
            let app = app(sites, &pubkey);
            let started = Instant::now();
            let result = tauri::async_runtime::block_on(async {
                let mut sites = Sites::default();
                let update = check(app.handle(), &mut sites, limits).await?;
                let version = update.ok_or(Error::Invalid)?.version;
                let checked = started.elapsed();
                let (update, data) =
                    obtain(app.handle(), &mut sites, limits, &version, |_| {}).await?;
                let host = update.download_url.host_str().map(String::from);
                Ok::<_, Error>((version, host, checked, data.len()))
            });
            let seconds = started.elapsed().as_secs_f64();
            match result {
                Ok((version, host, checked, bytes)) => eprintln!(
                    "{name}: version {version} from {host:?}, {bytes} bytes, check {:.1} s, total {seconds:.1} s",
                    checked.as_secs_f64()
                ),
                Err(error) => {
                    failed = name == "both";
                    eprintln!("{name}: {error:?} after {seconds:.1} s");
                }
            }
        }
        assert!(!failed);
    }
}

#[test]
fn worker_shutdown_has_one_deadline() -> std::io::Result<()> {
    let mut workers = crate::WorkerThreads::new();
    workers.spawn("ready", || {})?;
    let mut releases: Vec<mpsc::Sender<()>> = Vec::new();
    for name in ["slow-a", "slow-b"] {
        let (tx, rx) = mpsc::channel();
        releases.push(tx);
        workers.spawn(name, move || {
            let _ = rx.recv_timeout(Duration::from_secs(3));
        })?;
    }
    let started = Instant::now();
    let pending = workers.wait_until(started + Duration::from_millis(100));
    eprintln!(
        "Two stalled workers, 100 ms budget: {:?}",
        started.elapsed()
    );
    assert_eq!(pending, ["slow-a", "slow-b"]);
    assert!(started.elapsed() < Duration::from_secs(2));
    drop(releases);
    assert!(workers
        .wait_until(Instant::now() + Duration::from_secs(2))
        .is_empty());
    Ok(())
}
