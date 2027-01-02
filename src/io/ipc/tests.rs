use super::*;
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;

use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::Security::Authorization::{
    ConvertStringSidToSidW, GetNamedSecurityInfoW, GetSecurityInfo, SE_FILE_OBJECT,
    SE_KERNEL_OBJECT,
};
use windows::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACL, ACL_SIZE_INFORMATION, AclSizeInformation, DACL_SECURITY_INFORMATION,
    EqualSid, GetAce, GetAclInformation, OWNER_SECURITY_INFORMATION, PSID,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ALL_ACCESS, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING, READ_CONTROL,
};

/// Unique per-test pipe name so tests never touch the real LeanGet.IPC pipe.
/// The suffix is 32 hex digits (pid + tag hash + sequence) so the name passes
/// the LG-042 valid_pipe_name precheck in send_ipc_command_with_timeout
/// and the tests exercise the real client/server contract.
fn test_pipe_name(tag: &str) -> String {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let pid = u64::from(std::process::id());
    // FNV-1a over the tag and pid: stable per (pid, tag), no RNG needed.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in tag.bytes().chain(pid.to_le_bytes()) {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let seq = SEQ.fetch_add(1, Ordering::Relaxed) as u64;
    // Odd multiplier => bijective in seq, so names stay unique per call.
    let mix = seq.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ hash.rotate_left(23) ^ pid.rotate_left(41);
    format!("{PIPE_NAME_PREFIX}{hash:016x}{mix:016x}")
}

/// Writes a discovery-file fixture the way production claims do: exclusively
/// created with the protected current-user template DACL
/// (`create_private_claim_file`). Plain `fs::write` inherits the temp
/// directory's DACL, which the BA-owned branch of `read_discovery_handle_safe`
/// rightly refuses when the test process runs with a full administrator token
/// (its files are owned by BUILTIN\Administrators) - as on GitHub's Windows
/// runners, unlike a filtered-token developer shell. Rewrites of an existing
/// fixture keep its DACL and can use plain `fs::write`.
fn write_discovery_fixture(path: &Path, content: &[u8]) {
    use std::io::Write as _;
    let _ = fs::remove_file(path);
    let mut file = create_private_claim_file(path).expect("create discovery fixture");
    file.write_all(content).expect("write discovery fixture");
}

fn ok_handler(_cmd: IpcCommand) -> IpcResponse {
    IpcResponse::ok()
}

#[test]
fn oversized_ipc_batch_is_rejected_not_truncated() {
    let items: Vec<AddDownloadRequest> = (0..=MAX_BATCH_IPC_ITEMS)
        .map(|i| AddDownloadRequest {
            url: format!("https://example.com/{i}.zip"),
            ..Default::default()
        })
        .collect();
    let err = sanitize_remote_command(IpcCommand::AddBatch { items })
        .expect_err("201 items must be refused whole, not cut to 200");
    assert!(err.contains("limit is 200"), "{err}");
    let at_cap: Vec<AddDownloadRequest> = (0..MAX_BATCH_IPC_ITEMS)
        .map(|i| AddDownloadRequest {
            url: format!("https://example.com/{i}.zip"),
            ..Default::default()
        })
        .collect();
    assert!(sanitize_remote_command(IpcCommand::AddBatch { items: at_cap }).is_ok());
}

#[test]
fn valid_claim_is_stale_only_when_old_and_unchanged() {
    let path = std::env::temp_dir().join(format!("leanget-ipc-valid-claim-{}", std::process::id()));
    let name = format!("{PIPE_NAME_PREFIX}0123abcd");
    write_discovery_fixture(&path, name.as_bytes());
    let modified = fs::metadata(&path)
        .expect("metadata")
        .modified()
        .expect("mtime");

    // A fresh claim may be a winner still binding its pipe: never stale.
    assert!(!valid_claim_is_stale_at(&path, &name, modified));
    assert!(!valid_claim_is_stale_at(
        &path,
        &name,
        modified + Duration::from_secs(1)
    ));
    // Clearly old and unchanged: stale.
    assert!(valid_claim_is_stale_at(
        &path,
        &name,
        modified + Duration::from_secs(3)
    ));
    // A different name, or changed content, is never stale for this caller.
    assert!(!valid_claim_is_stale_at(
        &path,
        "\\\\.\\pipe\\LeanGet.IPC.other",
        modified + Duration::from_secs(30)
    ));
    fs::write(&path, "garbage").expect("rewrite claim");
    assert!(!valid_claim_is_stale_at(
        &path,
        &name,
        modified + Duration::from_secs(30)
    ));
    let _ = fs::remove_file(&path);
}

#[test]
fn stale_valid_claim_removal_rechecks_pipe_liveness_immediately_before_removing() {
    // P2-1: the claim looks stale at the first liveness probe, but the owner resumes and
    // binds its pipe before the removal step; the immediate re-check must refuse removal.
    use std::cell::Cell;

    let path =
        std::env::temp_dir().join(format!("leanget-ipc-stale-recheck-{}", std::process::id()));
    let name = format!("{PIPE_NAME_PREFIX}4567abcd");
    write_discovery_fixture(&path, name.as_bytes());
    OpenOptions::new()
        .write(true)
        .open(&path)
        .expect("open claim")
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(30))
        .expect("backdate claim");

    let probes = Cell::new(0u32);
    let became_live = |_: &str| {
        probes.set(probes.get() + 1);
        probes.get() > 1
    };
    // Legacy claim (no pid=): the owner-dead probe is never consulted.
    let owner_never_dead = |_: &DiscoveryClaim| false;
    assert!(
        !remove_stale_valid_claim_checked(&path, &name, &became_live, &owner_never_dead),
        "a pipe that is live at removal time must not lose its discovery claim"
    );
    assert!(path.exists(), "the live owner's claim file must survive");

    // Still dead at both probes: the stale claim is removed as before.
    let never_live = |_: &str| false;
    assert!(remove_stale_valid_claim_checked(
        &path,
        &name,
        &never_live,
        &owner_never_dead
    ));
    assert!(!path.exists());
}

#[test]
fn heartbeat_interval_stays_below_the_stale_age() {
    // LG-R17-003 invariant (also a compile-time assert next to the consts):
    // a live primary must heartbeat inside its own stale window.
    assert!(
        HEARTBEAT_INTERVAL < STALE_DISCOVERY_AGE,
        "heartbeat {HEARTBEAT_INTERVAL:?} must be below stale age {STALE_DISCOVERY_AGE:?}"
    );
    assert!(HEARTBEAT_INTERVAL <= Duration::from_millis(500));
}

/// Writes a crafted claim through the production private-DACL creation path so the
/// handle-safe reader accepts it also under an elevated (BA-owned) token, as on CI
/// runners; a plain `fs::write` inherits the temp-dir DACL, which the BA-owned
/// branch of `read_discovery_handle_safe` rightly refuses.
fn write_claim_with_private_dacl(path: &Path, content: &str) {
    let _ = fs::remove_file(path);
    let claimed = claim_pipe_name_with(path, |file| {
        std::io::Write::write_all(file, content.as_bytes())
    })
    .expect("write claim");
    assert!(claimed, "claim file should be newly created");
}

#[test]
fn v2_claim_is_stale_only_when_the_owner_is_dead() {
    // LG-R17-002: with a pid= line the owner verdict replaces age + pipe
    // liveness entirely. Probes are injected — no real process is killed.
    let path = std::env::temp_dir().join(format!("leanget-ipc-v2-stale-{}", std::process::id()));
    let name = format!("{PIPE_NAME_PREFIX}89abcdef0123456789abcdef01234567");
    let content = format_discovery_content(&name, Some(424_242), Some(133_700_000_000_000_000));
    write_claim_with_private_dacl(&path, &content);
    let modified = fs::metadata(&path)
        .expect("metadata")
        .modified()
        .expect("mtime");

    let owner_dead = |claim: &DiscoveryClaim| {
        assert_eq!(claim.owner_pid, Some(424_242));
        true
    };
    let owner_alive = |_: &DiscoveryClaim| false;
    let pipe_live = |_: &str| true;
    let pipe_dead = |_: &str| false;

    // Owner dead: stale even when young and even though the pipe name
    // answers (regardless of pipe visibility).
    assert!(valid_claim_is_stale_checked(
        &path,
        &name,
        modified,
        &pipe_live,
        &owner_dead,
    ));
    // Owner alive: never stale, even when old and the pipe is not bound yet.
    assert!(!valid_claim_is_stale_checked(
        &path,
        &name,
        modified + Duration::from_secs(3600),
        &pipe_dead,
        &owner_alive,
    ));

    // Removal follows the same verdict: dead owner loses the claim even
    // with a live pipe probe; a live owner keeps it even with a dead pipe.
    assert!(remove_stale_valid_claim_checked(
        &path,
        &name,
        &pipe_live,
        &owner_dead,
    ));
    assert!(!path.exists());
    write_claim_with_private_dacl(&path, &content);
    OpenOptions::new()
        .write(true)
        .open(&path)
        .expect("open claim")
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(3600))
        .expect("backdate claim");
    assert!(!remove_stale_valid_claim_checked(
        &path,
        &name,
        &pipe_dead,
        &owner_alive,
    ));
    assert!(path.exists(), "a live owner's claim must survive");
    let _ = fs::remove_file(&path);
}

#[test]
fn legacy_claim_without_pid_falls_back_to_pipe_liveness() {
    // LG-R17-002: no pid= line -> pre-R17 judgment (age + unchanged + pipe).
    let path =
        std::env::temp_dir().join(format!("leanget-ipc-legacy-stale-{}", std::process::id()));
    let name = format!("{PIPE_NAME_PREFIX}fedcba9876543210fedcba9876543210");
    write_claim_with_private_dacl(&path, &name);
    let modified = fs::metadata(&path)
        .expect("metadata")
        .modified()
        .expect("mtime");
    let later = modified + Duration::from_secs(3600);

    let owner_dead = |_: &DiscoveryClaim| true;
    let pipe_live = |_: &str| true;
    let pipe_dead = |_: &str| false;

    // Old + pipe dead -> stale (the owner probe is never consulted).
    assert!(valid_claim_is_stale_checked(
        &path,
        &name,
        later,
        &pipe_dead,
        &owner_dead,
    ));
    // Old + pipe live -> not stale, whatever the owner probe would say.
    assert!(!valid_claim_is_stale_checked(
        &path,
        &name,
        later,
        &pipe_live,
        &owner_dead,
    ));
    // Young -> not stale even with a dead pipe.
    assert!(!valid_claim_is_stale_checked(
        &path,
        &name,
        modified,
        &pipe_dead,
        &owner_dead,
    ));
    let _ = fs::remove_file(&path);
}

#[test]
fn heartbeat_touch_bumps_only_our_own_claim() {
    // LG-R17-003: the tick refreshes mtime only while the file still names
    // our pipe; a stealer's claim is left completely alone.
    let path = std::env::temp_dir().join(format!("leanget-ipc-heartbeat-{}", std::process::id()));
    let ours = format!("{PIPE_NAME_PREFIX}aaaaaaaabbbbbbbbccccccccdddddddd");
    let theirs = format!("{PIPE_NAME_PREFIX}11111111222222223333333344444444");
    let ours_content = format_discovery_content(&ours, Some(std::process::id()), Some(1));
    let backdate = |path: &Path| {
        OpenOptions::new()
            .write(true)
            .open(path)
            .expect("open claim")
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(3600))
            .expect("backdate claim");
    };
    let age = |path: &Path| {
        fs::metadata(path)
            .expect("metadata")
            .modified()
            .expect("mtime")
            .elapsed()
            .expect("mtime not in the future")
    };

    write_claim_with_private_dacl(&path, &ours_content);
    backdate(&path);
    assert!(
        heartbeat_touch_at(&path, &ours),
        "own claim must be touched"
    );
    assert!(age(&path) < Duration::from_secs(5), "mtime must be fresh");
    assert_eq!(
        fs::read_to_string(&path).expect("read claim"),
        ours_content,
        "the touch must not rewrite content"
    );

    // A stealer replaced the claim: no touch, mtime and content untouched.
    let theirs_content = format_discovery_content(&theirs, Some(999_999), Some(2));
    fs::write(&path, &theirs_content).expect("write stealer claim");
    backdate(&path);
    assert!(!heartbeat_touch_at(&path, &ours));
    assert!(age(&path) >= Duration::from_secs(3600));
    assert_eq!(
        fs::read_to_string(&path).expect("read claim"),
        theirs_content
    );

    // Missing file: no touch, and the tick must not recreate it.
    let _ = fs::remove_file(&path);
    assert!(!heartbeat_touch_at(&path, &ours));
    assert!(!path.exists());
}

#[test]
fn worker_budget_bounds_active_workers_and_releases_on_drop() {
    let budget = WorkerBudget::new();
    let permits: Vec<WorkerPermit> = (0..MAX_ACTIVE_WORKERS)
        .map(|_| budget.try_acquire().expect("slot within the bound"))
        .collect();
    assert!(
        budget.try_acquire().is_none(),
        "the bound must reject an extra worker"
    );
    drop(permits);
    assert!(
        budget.try_acquire().is_some(),
        "dropping permits must free slots"
    );
}

#[test]
fn current_user_sid_is_resolvable() {
    let sid = current_user_sid_string().expect("current user SID");
    assert!(sid.starts_with("S-1-"), "unexpected SID {sid}");
}

#[test]
fn pipe_security_descriptor_is_created() {
    let security = PipeSecurity::current_user_only().expect("security descriptor");
    assert!(
        !security.descriptor.is_invalid(),
        "the pipe DACL must be a valid security descriptor"
    );
}

fn sid_from_string(text: &str) -> PSID {
    let mut sid = PSID::default();
    // SAFETY: the SID string is valid UTF-16; the allocation is freed by the caller.
    unsafe {
        ConvertStringSidToSidW(&HSTRING::from(text), &mut sid).expect("convert SID");
    }
    sid
}

/// Asserts the DACL grants GENERIC_ALL to exactly the current user and SYSTEM,
/// and that Everyone has no ACE.
fn assert_pipe_dacl_aces(dacl: *mut ACL) {
    let mut info = ACL_SIZE_INFORMATION::default();
    // SAFETY: `dacl` comes from GetSecurityInfo and outlives this call.
    unsafe {
        GetAclInformation(
            dacl,
            (&raw mut info).cast(),
            std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
        .expect("ACL size information");
    }
    assert_eq!(info.AceCount, 2, "expected exactly two ACEs");

    let current = current_user_sid_string().expect("current SID");
    let expected = [
        sid_from_string(&current),
        sid_from_string("S-1-5-18"), // NT AUTHORITY\SYSTEM
    ];
    let everyone = sid_from_string("S-1-1-0");
    let mut seen = [false; 2];

    for index in 0..info.AceCount {
        let mut ace_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
        // SAFETY: the index is below the ACE count reported for this ACL.
        unsafe {
            GetAce(dacl, index, &mut ace_ptr).expect("ACE");
        }
        assert!(!ace_ptr.is_null(), "GetAce returned null");
        // SAFETY: `GetAce` returned a valid ACE pointer inside the live `dacl`; read the
        // fixed header defensively without assuming alignment beyond byte bounds.
        let ace = unsafe { (ace_ptr as *const ACCESS_ALLOWED_ACE).read_unaligned() };
        assert_eq!(ace.Header.AceType, 0, "only ACCESS_ALLOWED ACEs expected");
        // The SDDL's GENERIC_ALL is mapped to the pipe's FILE_ALL_ACCESS when the
        // descriptor is attached to the object (0x001F_01FF).
        assert_eq!(
            ace.Mask, FILE_ALL_ACCESS.0,
            "each ACE must grant full pipe access"
        );

        let sid_offset = std::mem::offset_of!(ACCESS_ALLOWED_ACE, SidStart);
        // SAFETY: `SidStart` lies inside the live `ACCESS_ALLOWED_ACE` inside `dacl`.
        let sid = PSID(unsafe { (ace_ptr as *mut u8).add(sid_offset) }.cast());
        // SAFETY: both `sid` (inside live `dacl`) and `everyone` (allocated by
        // `ConvertStringSidToSidW` above) are valid SIDs for the call.
        assert!(
            unsafe { EqualSid(sid, everyone) }.is_err(),
            "Everyone must not have an ACE on the pipe"
        );
        let mut matched = false;
        for (slot, wanted) in expected.iter().enumerate() {
            // SAFETY: both `sid` and `*wanted` are valid live SIDs for the call.
            if unsafe { EqualSid(sid, *wanted) }.is_ok() {
                seen[slot] = true;
                matched = true;
            }
        }
        assert!(matched, "unexpected SID in the pipe DACL");
    }
    assert!(
        seen.iter().all(|matched| *matched),
        "missing current-user/SYSTEM ACE"
    );

    for sid in expected.into_iter().chain([everyone]) {
        // SAFETY: these SIDs were allocated by ConvertStringSidToSidW above.
        unsafe {
            let _ = LocalFree(Some(HLOCAL(sid.0)));
        }
    }
}

#[test]
fn live_pipe_dacl_is_current_user_system_only() {
    let pipe = test_pipe_name("dacl");
    let _server = IpcServer::start(pipe.clone(), ok_handler).expect("server");

    // READ_CONTROL is part of the GENERIC_ALL the DACL grants the current user.
    // SAFETY: `HSTRING::from(pipe.as_str())` is a valid NUL-terminated UTF-16 pipe name
    // for the duration of the call; `CreateFileW` returns `Result` (never an invalid handle on Ok).
    let handle = unsafe {
        CreateFileW(
            &HSTRING::from(pipe.as_str()),
            READ_CONTROL.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    }
    .expect("open pipe for READ_CONTROL");

    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: `handle` is live for the call; `GetSecurityInfo` allocates `descriptor`
    // with `LocalAlloc` and returns `dacl` pointing inside it, freed below.
    let code = unsafe {
        GetSecurityInfo(
            handle,
            SE_KERNEL_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(&mut dacl),
            None,
            Some(&mut descriptor),
        )
    };
    assert_eq!(code, ERROR_SUCCESS, "GetSecurityInfo failed");
    assert!(!dacl.is_null(), "the live pipe has no DACL");

    assert_pipe_dacl_aces(dacl);

    // SAFETY: both handles/allocations are owned by this test.
    unsafe {
        let _ = LocalFree(Some(HLOCAL(descriptor.0)));
        let _ = CloseHandle(handle);
    }
}

#[test]
fn generated_pipe_names_are_unique_and_valid() {
    let first = generate_pipe_name().expect("GUID pipe name");
    let second = generate_pipe_name().expect("GUID pipe name");
    assert_ne!(first, second);
    assert!(valid_pipe_name(&first), "{first}");
    assert!(valid_pipe_name(&second), "{second}");
    assert!(
        !valid_pipe_name(r"\\.\pipe\evil"),
        "foreign namespace rejected"
    );
    assert!(
        !valid_pipe_name(&format!("{PIPE_NAME_PREFIX}abc\n")),
        "control characters rejected"
    );
    assert!(
        !valid_pipe_name(&format!("{PIPE_NAME_PREFIX}abc123")),
        "short (non-GUID) suffixes are not published names (LG-021)"
    );
    assert!(pipe_server_image_is_leanget(
        "leanget.exe",
        Path::new(r"C:\app\leanget.exe")
    ));
    assert!(pipe_server_image_is_leanget(
        "LEANGET.EXE",
        Path::new(r"C:\app\leanget.exe")
    ));
    assert!(
        pipe_server_image_is_leanget(
            "leanget-632d0eb5927754bc.exe",
            Path::new(r"C:\app\leanget.exe")
        ),
        "cargo test harness binary"
    );
    assert!(!pipe_server_image_is_leanget(
        "evil.exe",
        Path::new(r"C:\app\leanget.exe")
    ));
    assert!(!pipe_server_image_is_leanget(
        "notleanget.exe",
        Path::new(r"C:\app\leanget.exe")
    ));
    assert!(!pipe_server_image_is_leanget(
        "leanget.exe.mui",
        Path::new(r"C:\app\leanget.exe")
    ));
    // LG-010 production path: exact expected path only (case/slashes normalized).
    assert!(pipe_image_matches_expected(
        r"C:\LeanGet\leanget.exe",
        Path::new(r"c:/leanget/LEANGET.EXE")
    ));
    assert!(pipe_image_matches_expected(
        r"\\?\C:\LeanGet\leanget.exe",
        Path::new(r"C:\LeanGet\leanget.exe")
    ));
    assert!(
        !pipe_image_matches_expected(r"C:\Temp\leanget.exe", Path::new(r"C:\LeanGet\leanget.exe")),
        "same basename in another directory must not pass"
    );
    assert!(
        !pipe_image_matches_expected(
            r"C:\LeanGet\leanget-other.exe",
            Path::new(r"C:\LeanGet\leanget.exe")
        ),
        "a leanget-*.exe lookalike beside the real exe must not pass"
    );
}

#[test]
fn pipe_client_sibling_host_matching_normalizes_case_slashes_and_verbatim_prefix() {
    let expected = Path::new(r"C:\Apps\LeanGet\leanget.exe");
    assert!(pipe_client_is_sibling_host(
        r"C:\Apps\LeanGet\leanget-host.exe",
        expected
    ));
    assert!(
        pipe_client_is_sibling_host(r"c:\apps\leanget\LEANGET-HOST.EXE", expected),
        "mixed ASCII case must match"
    );
    assert!(
        pipe_client_is_sibling_host("C:/Apps/LeanGet/leanget-host.exe", expected),
        "forward slashes must match"
    );
    assert!(
        pipe_client_is_sibling_host(r"\\?\C:\Apps\LeanGet\leanget-host.exe", expected),
        "extended-length prefix on the image must match"
    );
    assert!(
        pipe_client_is_sibling_host(
            r"C:\Apps\LeanGet\leanget-host.exe",
            Path::new(r"\\?\C:\Apps\LeanGet\leanget.exe")
        ),
        "extended-length prefix on the expected path must match"
    );
    assert!(
        !pipe_client_is_sibling_host(r"C:\Other\leanget-host.exe", expected),
        "host in a different directory must not pass"
    );
    assert!(
        !pipe_client_is_sibling_host(r"C:\Apps\LeanGet\leanget.exe", expected),
        "the app exe itself is not the sibling host"
    );
    assert!(
        !pipe_client_is_sibling_host(r"C:\Apps\LeanGet\evil.exe", expected),
        "a foreign exe in the same directory must not pass"
    );
    assert!(
        !pipe_client_is_sibling_host(
            r"C:\Apps\LeanGet\leanget-host.exe",
            Path::new("leanget.exe")
        ),
        "a bare expected name has no parent directory"
    );
    assert!(
        pipe_client_is_sibling_host(
            r"\\?\UNC\Server\Share\LeanGet\leanget-host.exe",
            Path::new(r"\\Server\Share\LeanGet\leanget.exe")
        ),
        "extended-length UNC prefix must normalize to the plain UNC path"
    );
    assert!(
        pipe_client_is_sibling_host(
            r"\\Server\Share\LeanGet\leanget-host.exe",
            Path::new(r"\\?\UNC\Server\Share\LeanGet\leanget.exe")
        ),
        "plain UNC image must match an extended-length UNC expected path"
    );
}

#[test]
fn owner_check_accepts_user_and_token_owner_but_not_foreign_sids() {
    let user = "S-1-5-21-1-2-3-1001";
    let admins = "S-1-5-32-544";
    assert!(owner_matches_current_token(user, Some(user), Some(admins)));
    // Elevated admin token: Windows stamps the Administrators group as file owner.
    assert!(owner_matches_current_token(
        admins,
        Some(user),
        Some(admins)
    ));
    assert!(owner_matches_current_token(
        "s-1-5-32-544",
        Some(user),
        Some(admins)
    ));
    assert!(!owner_matches_current_token(
        "S-1-5-21-9-9-9-1001",
        Some(user),
        Some(admins)
    ));
    assert!(!owner_matches_current_token(admins, None, None));
}

#[test]
fn token_owner_sid_is_available() {
    let owner = current_token_owner_sid_string().expect("token owner SID");
    assert!(owner.starts_with("S-1-"), "unexpected owner SID: {owner}");
}

#[test]
fn discovery_claim_is_atomic_and_only_removes_its_own_name() {
    let dir = std::env::temp_dir().join(format!("leanget_ipc_claim_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let path = dir.join("LeanGet").join("ipc-pipe");
    let first = r"\\.\pipe\LeanGet.IPC.aaaa";
    let second = r"\\.\pipe\LeanGet.IPC.bbbb";

    assert!(claim_pipe_name_at(&path, first).expect("first claim"));
    assert!(!claim_pipe_name_at(&path, second).expect("second claim"));
    // LG-R17-002: the claim carries our pid and process start under the name.
    let claim =
        parse_discovery_content(&fs::read_to_string(&path).expect("read")).expect("claim parses");
    assert_eq!(claim.pipe_name, first);
    assert_eq!(claim.owner_pid, Some(std::process::id()));
    assert!(claim.owner_start_filetime.is_some_and(|start| start > 0));

    unpublish_pipe_name_at(&path, second);
    assert!(path.exists(), "a mismatched name must not remove the claim");
    unpublish_pipe_name_at(&path, first);
    assert!(!path.exists());

    let _ = fs::remove_dir_all(&dir);
}

// RB-06: the discovery file gets an explicit current-user-only DACL/owner instead of
// inheriting the parent directory's ACL.
#[test]
fn discovery_claim_file_is_owned_by_current_user_with_a_private_dacl() {
    let dir = std::env::temp_dir().join(format!("leanget_ipc_claim_acl_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let path = dir.join("LeanGet").join("ipc-pipe");
    let name = r"\\.\pipe\LeanGet.IPC.0123456789abcdef0123456789abcdef";
    assert!(claim_pipe_name_at(&path, name).expect("claim"));
    // LG-R17-002: line-1 pipe name parses out of the v2 content.
    assert_eq!(
        read_discovery_capped(&path)
            .and_then(|raw| parse_discovery_content(&raw))
            .map(|claim| claim.pipe_name)
            .as_deref(),
        Some(name)
    );

    let wide = HSTRING::from(path.as_os_str());
    let mut owner = PSID::default();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: `wide` is a valid NUL-terminated path; the returned SID/DACL/descriptor
    // are owned by the single allocation freed below.
    let code = unsafe {
        GetNamedSecurityInfoW(
            &wide,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            Some(&mut dacl),
            None,
            &mut descriptor,
        )
    };
    assert_eq!(code, ERROR_SUCCESS, "GetNamedSecurityInfoW failed");
    assert!(!dacl.is_null(), "the discovery file has no DACL");

    let current = sid_from_string(&current_user_sid_string().expect("current SID"));
    let token_owner = current_token_owner_sid_string()
        .ok()
        .map(|s| sid_from_string(&s));
    // SAFETY: all SIDs are valid allocations owned by this test for the comparisons.
    // A file created without an explicit owner gets the token owner (the user for
    // a normal token, BUILTIN\\Administrators for an elevated one, as on CI
    // runners), so either identity of the current token proves ownership — the
    // same rule `file_is_owned_by_current_user` applies in production (section 99).
    let owned_by_user = unsafe { EqualSid(owner, current) }.is_ok();
    let owned_by_token_owner = token_owner
        .as_ref()
        .is_some_and(|sid| unsafe { EqualSid(owner, *sid) }.is_ok());
    assert!(
        owned_by_user || owned_by_token_owner,
        "the discovery file must be owned by the current user or token owner"
    );
    assert_pipe_dacl_aces(dacl);

    // SAFETY: allocations/handles are owned by this test.
    unsafe {
        let _ = LocalFree(Some(HLOCAL(descriptor.0)));
        let _ = LocalFree(Some(HLOCAL(current.0)));
        if let Some(sid) = token_owner {
            let _ = LocalFree(Some(HLOCAL(sid.0)));
        }
    }
    assert!(read_discovery_capped(&dir.join("missing")).is_none());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn failed_discovery_write_removes_the_partial_claim() {
    let dir = std::env::temp_dir().join(format!("leanget_ipc_claim_fail_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let path = dir.join("LeanGet").join("ipc-pipe");

    let err = claim_pipe_name_with(&path, |_file| Err(std::io::Error::other("disk full")))
        .expect_err("the failing writer must surface an error");
    assert_eq!(err.kind(), std::io::ErrorKind::Other);
    assert!(
        !path.exists(),
        "a failed claim must not leave a partial discovery file behind"
    );

    // The next startup can claim the same path instead of seeing a stale `AlreadyExists`.
    assert!(claim_pipe_name_at(&path, r"\\.\pipe\LeanGet.IPC.cccc").expect("retry claim"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn stale_invalid_discovery_file_is_discarded_but_valid_claims_survive() {
    let dir = std::env::temp_dir().join(format!("leanget_ipc_stale_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let path = dir.join("LeanGet").join("ipc-pipe");
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    let age = |path: &Path, seconds: u64| {
        let file = OpenOptions::new().write(true).open(path).expect("open");
        file.set_modified(std::time::SystemTime::now() - Duration::from_secs(seconds))
            .expect("set mtime");
    };

    // A crash artifact: empty and old -> removed so the next start can claim.
    write_discovery_fixture(&path, b"");
    age(&path, 30);
    assert!(discard_stale_discovery_file_at(
        &path,
        Duration::from_secs(2)
    ));
    assert!(!path.exists());

    // A valid claim is never removed, no matter how old.
    write_discovery_fixture(
        &path,
        br"\\.\pipe\LeanGet.IPC.0123456789abcdef0123456789abcdef",
    );
    age(&path, 3600);
    assert!(!discard_stale_discovery_file_at(
        &path,
        Duration::from_secs(2)
    ));
    assert!(path.exists());

    // A fresh invalid file may still be a claim being written right now; keep it.
    fs::write(&path, b"").expect("write fresh empty");
    assert!(!discard_stale_discovery_file_at(
        &path,
        Duration::from_secs(2)
    ));
    assert!(path.exists());

    let _ = fs::remove_dir_all(&dir);
}

fn connect_raw(pipe: &str) -> std::fs::File {
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(pipe)
        .expect("raw client connects")
}

#[test]
fn second_server_on_same_pipe_is_rejected() {
    let pipe = test_pipe_name("single");
    let _first = IpcServer::start(pipe.clone(), ok_handler).expect("first server");
    assert!(
        matches!(
            IpcServer::start(pipe, ok_handler),
            Err(IpcError::AlreadyRunning)
        ),
        "a second server must not be able to claim the same pipe name"
    );
}

#[test]
fn early_server_holds_requests_until_handler_is_installed() {
    let pipe = test_pipe_name("early");
    let (_server, slot) = IpcServer::start_early(pipe.clone()).expect("early server");

    let client_pipe = pipe.clone();
    let client = thread::spawn(move || send_ipc_command(&client_pipe, &IpcCommand::ShowMain));
    thread::sleep(Duration::from_millis(300));
    assert!(
        !client.is_finished(),
        "a request arriving during startup must wait for the handler, not be rejected"
    );

    slot.install(ok_handler);
    let resp = client.join().expect("client thread").expect("response");
    assert_eq!(resp, IpcResponse::ok());
}

#[test]
fn early_server_also_claims_the_pipe_exclusively() {
    let pipe = test_pipe_name("earlyexcl");
    let (_server, _slot) = IpcServer::start_early(pipe.clone()).expect("early server");
    assert!(matches!(
        IpcServer::start_early(pipe),
        Err(IpcError::AlreadyRunning)
    ));
}

#[test]
fn pipe_clients_cannot_choose_internal_fields() {
    let pipe = test_pipe_name("targetdir");
    let received = Arc::new(Mutex::new(Vec::new()));
    let rec = Arc::clone(&received);
    let _server = IpcServer::start(pipe.clone(), move |cmd| {
        rec.lock().expect("lock").push(cmd);
        IpcResponse::ok()
    })
    .expect("server");

    let resp = send_ipc_command(
        &pipe,
        &IpcCommand::AddDownload(AddDownloadRequest {
            url: "https://example.com/a.bin".to_string(),
            target_dir: Some(std::path::PathBuf::from(r"C:\Windows\System32")),
            expected_sha256: Some("a".repeat(64)),
            force_duplicate: true,
            ..Default::default()
        }),
    )
    .expect("add_download");
    assert_eq!(resp, IpcResponse::ok());

    let log = received.lock().expect("lock");
    match &log[0] {
        IpcCommand::AddDownload(req) => {
            assert_eq!(req.url, "https://example.com/a.bin");
            assert!(
                req.target_dir.is_none(),
                "target_dir from the pipe must be dropped"
            );
            assert!(
                req.expected_sha256.is_none(),
                "expected_sha256 from the pipe must be dropped"
            );
            assert!(
                !req.force_duplicate,
                "force_duplicate from the pipe must be cleared"
            );
        }
        other => panic!("unexpected command {other:?}"),
    }
}

#[test]
fn stalled_client_does_not_block_other_clients() {
    let pipe = test_pipe_name("stall");
    let _server = IpcServer::start(pipe.clone(), ok_handler).expect("server");

    // Connects and never sends a byte.
    let _stalled = connect_raw(&pipe);

    let resp =
        send_ipc_command(&pipe, &IpcCommand::Ping).expect("ping while another client stalls");
    assert_eq!(resp, IpcResponse::ok());
}

#[test]
fn dropping_server_with_stalled_client_returns_promptly() {
    let pipe = test_pipe_name("dropstall");
    let server = IpcServer::start(pipe.clone(), ok_handler).expect("server");
    let _stalled = connect_raw(&pipe);
    // Let the server pick up the stalled connection.
    thread::sleep(Duration::from_millis(100));

    let (tx, rx) = std::sync::mpsc::channel();
    thread::spawn(move || {
        drop(server);
        let _ = tx.send(());
    });
    assert!(
        rx.recv_timeout(Duration::from_secs(5)).is_ok(),
        "IpcServer::drop hung while a client was stalled"
    );
}

#[test]
fn clients_that_connect_and_vanish_do_not_kill_the_server() {
    let pipe = test_pipe_name("vanish");
    let _server = IpcServer::start(pipe.clone(), ok_handler).expect("server");
    for _ in 0..8 {
        drop(OpenOptions::new().read(true).write(true).open(&pipe));
    }
    let resp = send_ipc_command(&pipe, &IpcCommand::Ping).expect("ping after vanishing clients");
    assert_eq!(resp, IpcResponse::ok());
}

#[test]
fn ipc_round_trip_ping_and_add_download() {
    let pipe = test_pipe_name("roundtrip");
    let received = Arc::new(Mutex::new(Vec::new()));
    let rec_clone = Arc::clone(&received);

    let _server = IpcServer::start(pipe.clone(), move |cmd| {
        rec_clone.lock().expect("lock").push(cmd);
        IpcResponse::ok()
    })
    .expect("start server");

    let ping_resp = send_ipc_command(&pipe, &IpcCommand::Ping).expect("ping");
    assert_eq!(ping_resp, IpcResponse::ok());

    let add_resp = send_ipc_command(
        &pipe,
        &IpcCommand::AddDownload(AddDownloadRequest {
            url: "https://example.com/archive.zip".to_string(),
            filename: Some("archive.zip".to_string()),
            ..Default::default()
        }),
    )
    .expect("add_download");
    assert_eq!(add_resp, IpcResponse::ok());

    let log = received.lock().expect("lock");
    assert_eq!(log.len(), 2);
    assert!(matches!(log[0], IpcCommand::Ping));
    assert!(matches!(log[1], IpcCommand::AddDownload(_)));
}

#[test]
fn requests_accept_the_version_field_and_refuse_a_newer_protocol() {
    assert!(matches!(
        decode_request(r#"{"cmd":"ping"}"#),
        Ok(IpcCommand::Ping)
    ));
    assert!(matches!(
        decode_request(r#"{"cmd":"ping","v":1}"#),
        Ok(IpcCommand::Ping)
    ));
    match decode_request(r#"{"cmd":"add_download","v":1,"url":"https://example.com/a.zip"}"#) {
        Ok(IpcCommand::AddDownload(req)) => assert_eq!(req.url, "https://example.com/a.zip"),
        other => panic!("unexpected {other:?}"),
    }

    let refused = decode_request(r#"{"cmd":"ping","v":99}"#).expect_err("newer protocol");
    assert!(!refused.ok);
    assert!(
        refused
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("Update LeanGet")
    );
    assert!(decode_request("not json").is_err());

    // F2: a present "v" that is not an unsigned integer >= 1 must be refused, not treated as v1.
    for line in [
        r#"{"cmd":"ping","v":"99"}"#,
        r#"{"cmd":"ping","v":1.5}"#,
        r#"{"cmd":"ping","v":-1}"#,
        r#"{"cmd":"ping","v":0}"#,
        r#"{"cmd":"ping","v":99999999999999999999999999}"#,
    ] {
        let refused = decode_request(line).expect_err("invalid protocol version must be refused");
        assert!(!refused.ok, "{line}");
        assert!(
            refused
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("protocol"),
            "{line}: {refused:?}"
        );
    }
}

#[test]
fn replies_carry_protocol_and_version_and_old_replies_still_parse() {
    let json = serde_json::to_value(IpcResponse::ok()).expect("encode");
    assert_eq!(json["protocol"], IPC_PROTOCOL_VERSION);
    assert_eq!(json["app_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(IpcResponse::err("x").protocol, Some(IPC_PROTOCOL_VERSION));

    let old: IpcResponse = serde_json::from_str(r#"{"ok":true,"error":null}"#).expect("old reply");
    assert!(old.ok);
    assert_eq!(old.protocol, None);

    // F10: a reply omitting ok/error still parses (false / None).
    let sparse: IpcResponse =
        serde_json::from_str(r#"{"protocol":1}"#).expect("reply without ok/error");
    assert!(!sparse.ok);
    assert_eq!(sparse.error, None);
    assert_eq!(old.added, None);
    assert_eq!(old.failed, None);

    assert!(json.get("added").is_none());
    assert!(json.get("failed").is_none());
    // LG-R15-006: plain ok replies omit the additive dedup fields; old replies
    // without them parse as not-deduped.
    assert!(json.get("already_queued").is_none());
    assert!(json.get("already_queued_count").is_none());
    assert!(!old.already_queued);
    assert_eq!(old.already_queued_count, None);
    assert!(!sparse.already_queued);

    let deduped = IpcResponse::already_queued();
    assert!(deduped.ok && deduped.already_queued);
    let deduped_json = serde_json::to_value(&deduped).expect("encode deduped");
    assert_eq!(deduped_json["already_queued"], true);
    let deduped_back: IpcResponse =
        serde_json::from_str(&deduped_json.to_string()).expect("round-trip deduped");
    assert!(deduped_back.already_queued);

    let batch = IpcResponse::batch_result_with_dedup(
        2,
        3,
        0,
        None,
        vec!["https://a/1".to_string(), "https://a/2".to_string()],
    );
    assert!(batch.ok, "created + already-queued with no failures is ok");
    assert_eq!(batch.added, Some(2));
    assert_eq!(batch.already_queued_count, Some(3));
    assert!(batch.already_queued);
    let dedup_only = IpcResponse::batch_result_with_dedup(0, 2, 0, None, Vec::new());
    assert!(dedup_only.ok, "a batch of only duplicates still landed");
    assert_eq!(dedup_only.added, Some(0));

    let partial = IpcResponse::batch_result(3, 2, Some("2 failed".to_string()));
    assert!(!partial.ok);
    assert_eq!(partial.added, Some(3));
    assert_eq!(partial.failed, Some(2));
    let full = IpcResponse::batch_result(5, 0, None);
    assert!(full.ok);
    assert_eq!(full.added, Some(5));
    assert_eq!(full.failed, Some(0));
}

#[test]
fn send_ipc_command_with_timeout_bounds_slow_handler() {
    let pipe = test_pipe_name("timeout");
    let _server = IpcServer::start(pipe.clone(), |_| {
        thread::sleep(Duration::from_millis(500));
        IpcResponse::ok()
    })
    .expect("server");

    let started = Instant::now();
    let err = send_ipc_command_with_timeout(&pipe, &IpcCommand::Ping, Duration::from_millis(80))
        .expect_err("must time out before slow handler replies");
    assert!(matches!(err, IpcError::Io(ref e) if e.kind() == std::io::ErrorKind::TimedOut));
    assert!(started.elapsed() < Duration::from_millis(400));
}

#[test]
fn client_refuses_a_reply_spoken_in_a_newer_protocol() {
    // F10: a reply whose protocol exceeds ours must surface as an error, not be consumed as v1.
    let pipe = test_pipe_name("newerproto");
    let _server = IpcServer::start(pipe.clone(), |_| IpcResponse {
        protocol: Some(IPC_PROTOCOL_VERSION + 1),
        ..IpcResponse::ok()
    })
    .expect("server");

    let err = send_ipc_command(&pipe, &IpcCommand::Ping)
        .expect_err("a newer-protocol reply must be refused");
    assert!(
        matches!(err, IpcError::Io(ref e) if e.kind() == std::io::ErrorKind::InvalidData),
        "{err:?}"
    );
}

#[test]
fn invalid_utf8_request_line_is_refused_not_lossy_parsed() {
    // F6: invalid UTF-8 is a hard InvalidData refusal, never a lossy replacement parse.
    let err = request_line_from_bytes(vec![b'{', 0xFF, 0xFE, b'}'])
        .expect_err("invalid UTF-8 must be refused");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    assert_eq!(
        request_line_from_bytes(br#"{"cmd":"ping"}"#.to_vec()).expect("valid UTF-8"),
        r#"{"cmd":"ping"}"#
    );
}

#[test]
fn request_lines_accept_max_plus_newline_and_reject_one_byte_more() {
    let mut exact = Vec::new();
    assert!(
        !append_request_chunk(&mut exact, &vec![b'a'; MAX_PIPE_REQUEST_BYTES])
            .expect("exactly at the cap is allowed")
    );
    assert!(append_request_chunk(&mut exact, b"\n").expect("newline completes it"));
    assert_eq!(exact.len(), MAX_PIPE_REQUEST_BYTES);

    let mut over = Vec::new();
    let err = append_request_chunk(&mut over, &vec![b'a'; MAX_PIPE_REQUEST_BYTES + 1])
        .expect_err("one byte over the cap");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    assert!(over.is_empty(), "the oversized payload is not stored");

    // The newline does not count against the payload cap.
    let mut acc = vec![b'x'; MAX_PIPE_REQUEST_BYTES];
    let err = append_request_chunk(&mut acc, b"y\n").expect_err("one payload byte over");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    assert_eq!(
        acc.len(),
        MAX_PIPE_REQUEST_BYTES,
        "the oversized byte is not stored"
    );
}

#[test]
fn response_lines_accept_max_plus_newline_and_reject_one_byte_more() {
    // Exactly at the payload cap plus the framing newline is a valid response.
    let at_cap = format!("{}\n", "x".repeat(MAX_PIPE_REQUEST_BYTES));
    assert_eq!(
        validate_response_line(&at_cap)
            .expect("exactly at the cap")
            .len(),
        MAX_PIPE_REQUEST_BYTES
    );

    // One payload byte over the cap is rejected, with or without the framing newline.
    let over = format!("{}\n", "x".repeat(MAX_PIPE_REQUEST_BYTES + 1));
    assert!(matches!(
        validate_response_line(&over),
        Err(IpcError::Io(err)) if err.kind() == std::io::ErrorKind::InvalidData
    ));
    assert!(matches!(
        validate_response_line(&"x".repeat(MAX_PIPE_REQUEST_BYTES + 1)),
        Err(IpcError::Io(err)) if err.kind() == std::io::ErrorKind::InvalidData
    ));

    // A payload at the cap without the framing newline is a truncated response.
    assert!(matches!(
        validate_response_line(&"x".repeat(MAX_PIPE_REQUEST_BYTES)),
        Err(IpcError::Io(err)) if err.kind() == std::io::ErrorKind::InvalidData
    ));
    assert!(matches!(
        validate_response_line("{\"ok\":true}"),
        Err(IpcError::Io(err)) if err.kind() == std::io::ErrorKind::InvalidData
    ));
    assert!(matches!(
        validate_response_line("\n"),
        Err(IpcError::EmptyResponse)
    ));
    assert_eq!(
        validate_response_line("{\"ok\":true}\n").expect("valid"),
        "{\"ok\":true}"
    );
}

// LG-R16-002 corpus: malformed pipe input must be refused (or, where the IPC
// boundary deliberately defers to the engine, passed through unchanged) —
// never panic. The pipeline mirrors `serve_connection`:
// `append_request_chunk` -> `request_line_from_bytes` -> `decode_request`
// -> `sanitize_remote_command`. `decode_request` takes `&str`, so invalid
// UTF-8 enters through `request_line_from_bytes`, exactly as on the pipe.
// `add_download_inner` is not reached: the IPC harness has no engine
// fixture, so userinfo/fragment/scheme stripping and filename sanitizing
// downstream of this boundary stay out of scope here.

fn corpus_decode_and_sanitize(line: &str) -> Result<IpcCommand, String> {
    let cmd = decode_request(line)
        .map_err(|refused| refused.error.unwrap_or_else(|| "refused".into()))?;
    sanitize_remote_command(cmd)
}

fn corpus_pipeline_line(line: &str) -> Result<IpcCommand, String> {
    let mut acc = Vec::new();
    append_request_chunk(&mut acc, line.as_bytes()).map_err(|e| e.to_string())?;
    let line = request_line_from_bytes(acc).map_err(|e| e.to_string())?;
    corpus_decode_and_sanitize(&line)
}

fn corpus_pipeline_bytes(bytes: &[u8]) -> Result<IpcCommand, String> {
    let mut acc = Vec::new();
    append_request_chunk(&mut acc, bytes).map_err(|e| e.to_string())?;
    let line = request_line_from_bytes(acc).map_err(|e| e.to_string())?;
    corpus_decode_and_sanitize(&line)
}

#[test]
fn corpus_protocol_version_shapes_are_refused_without_panic() {
    // Every non-u64>=1 "v" shape is a protocol refusal (F2), never silently v1:
    // floats (integral or not), negatives, zero, >u64::MAX, and non-numbers.
    for line in [
        r#"{"cmd":"ping","v":1.0}"#,
        r#"{"cmd":"ping","v":1.5}"#,
        r#"{"cmd":"ping","v":1e2}"#,
        r#"{"cmd":"ping","v":-1}"#,
        r#"{"cmd":"ping","v":0}"#,
        r#"{"cmd":"ping","v":99999999999999999999999999}"#, // > u64::MAX
        r#"{"cmd":"ping","v":"1"}"#,
        r#"{"cmd":"ping","v":null}"#,
        r#"{"cmd":"ping","v":true}"#,
        r#"{"cmd":"ping","v":[1]}"#,
        r#"{"cmd":"ping","v":{"n":1}}"#,
        r#"{"cmd":"ping","v":2}"#, // well-formed but newer than IPC_PROTOCOL_VERSION
    ] {
        let err = corpus_pipeline_line(line).expect_err("corpus protocol shape must be refused");
        assert!(err.contains("protocol"), "{line}: {err}");
    }
    // Legacy paths stay open: a missing "v" is protocol 1, and v=1 is accepted.
    assert!(matches!(
        corpus_pipeline_line(r#"{"cmd":"ping"}"#),
        Ok(IpcCommand::Ping)
    ));
    assert!(matches!(
        corpus_pipeline_line(r#"{"cmd":"ping","v":1}"#),
        Ok(IpcCommand::Ping)
    ));
    assert!(matches!(
        corpus_pipeline_line(r#"{"cmd":"add_download","url":"https://example.com/a.zip"}"#),
        Ok(IpcCommand::AddDownload(_))
    ));
}

#[test]
fn corpus_duplicate_keys_are_refused_at_any_level() {
    // Duplicate keys (including escaped spellings and nested objects) are
    // refused instead of serde_json last-wins: a smuggled second cmd/url
    // must never silently replace the first.
    for line in [
        r#"{"cmd":"ping","v":2,"v":1}"#,
        r#"{"cmd":"ping","cmd":"show_main","v":1}"#,
        r#"{"cmd":"add_download","v":1,"url":"https://example.com/first.zip","url":"https://example.com/second.zip"}"#,
        r#"{"cmd":"ping","\u0063md":"show_main"}"#,
        r#"{"cmd":"add_batch","items":[{"url":"https://a/1","url":"https://a/2"}]}"#,
    ] {
        let err = corpus_pipeline_line(line).expect_err("duplicate keys must be refused");
        assert!(err.contains("duplicate"), "{line}: {err}");
    }
    // The same key in sibling objects is not a duplicate.
    assert!(matches!(
        corpus_pipeline_line(
            r#"{"cmd":"add_batch","items":[{"url":"https://a/1"},{"url":"https://a/2"}]}"#
        ),
        Ok(IpcCommand::AddBatch { .. })
    ));
    // A colon inside a string value is not a key.
    assert!(matches!(
        corpus_pipeline_line(
            r#"{"cmd":"add_download","url":"https://example.com/a.zip","filename":"x:\\y.zip"}"#
        ),
        Ok(IpcCommand::AddDownload(_))
    ));
}

#[test]
fn extra_data_after_request_line_is_refused() {
    let mut acc = Vec::new();
    assert!(
        append_request_chunk(&mut acc, b"{\"cmd\":\"ping\"}\n{\"cmd\":\"show_main\"}").is_err()
    );
    let mut acc = Vec::new();
    assert!(append_request_chunk(&mut acc, b"{\"cmd\":\"ping\"}\r\n").is_ok());
}

#[test]
fn sid_template_shape_is_strict() {
    assert!(valid_sid_string("S-1-5-21-1-2-3-1001"));
    assert!(!valid_sid_string("S-1-5-21-1-2-3-1001)(A;;GA;;;WD"));
    assert!(!valid_sid_string("WD"));
    assert!(!valid_sid_string("S-1-"));
    assert!(!valid_sid_string("S--1-5"));
}

#[test]
fn corpus_batch_shapes_and_deep_nesting_are_refused_without_panic() {
    // 201 items over the wire: decode succeeds, sanitize refuses the batch
    // whole (never silently truncates to the cap).
    let items = (0..=MAX_BATCH_IPC_ITEMS)
        .map(|i| format!(r#"{{"url":"https://example.com/{i}.zip"}}"#))
        .collect::<Vec<_>>()
        .join(",");
    let line = format!(r#"{{"cmd":"add_batch","v":1,"items":[{items}]}}"#);
    let err = corpus_pipeline_line(&line).expect_err("201 items must be refused whole");
    assert!(err.contains("limit is 200"), "{err}");

    // Non-object batch items, a non-array items field, and missing items
    // all fail at decode.
    for line in [
        r#"{"cmd":"add_batch","v":1,"items":[1,"x",null,true,[]]}"#,
        r#"{"cmd":"add_batch","v":1,"items":{"url":"https://example.com/a.zip"}}"#,
        r#"{"cmd":"add_batch","v":1}"#, // items is required
    ] {
        assert!(corpus_pipeline_line(line).is_err(), "{line}");
    }

    // ~100 levels of nesting where a string belongs: parses as a value, then
    // fails the typed field (no stack overflow in decode/sanitize).
    let nested = format!("{}{}", "[".repeat(100), "]".repeat(100));
    let line = format!(r#"{{"cmd":"add_download","v":1,"url":{nested}}}"#);
    assert!(
        corpus_pipeline_line(&line).is_err(),
        "nested url must be refused"
    );
    // Far past serde_json's recursion limit the value parse itself refuses.
    let deep = format!("{}{}", "[".repeat(300), "]".repeat(300));
    let line = format!(r#"{{"cmd":"ping","v":1,"x":{deep}}}"#);
    assert!(
        corpus_pipeline_line(&line).is_err(),
        "over-limit nesting must be refused"
    );
}

#[test]
fn corpus_oversized_lines_and_invalid_utf8_are_refused_without_panic() {
    // A ~256 KiB single field pushes the whole line over the framing cap
    // (MAX_PIPE_REQUEST_BYTES), so the pipe refuses it before decode.
    let huge = "a".repeat(256 * 1024);
    let line = format!(
        r#"{{"cmd":"add_download","v":1,"url":"https://example.com/a.zip","filename":"{huge}"}}"#
    );
    let err = corpus_pipeline_line(&line).expect_err("over-cap line must be refused");
    assert!(err.contains("maximum size"), "{err}");

    // Exactly at the cap the same shape is accepted end to end...
    let with_pad = |pad: &str| {
        format!(
            r#"{{"cmd":"add_download","v":1,"url":"https://example.com/a.zip","filename":"{pad}"}}"#
        )
    };
    let overhead = with_pad("").len();
    let at_cap = with_pad(&"a".repeat(MAX_PIPE_REQUEST_BYTES - overhead));
    assert_eq!(at_cap.len(), MAX_PIPE_REQUEST_BYTES);
    assert!(matches!(
        corpus_pipeline_line(&at_cap),
        Ok(IpcCommand::AddDownload(_))
    ));
    // ...and one byte more is not (framing refuses; decode is never reached).
    let over_cap = with_pad(&"a".repeat(MAX_PIPE_REQUEST_BYTES - overhead + 1));
    assert!(corpus_pipeline_line(&over_cap).is_err());

    // Invalid UTF-8 cannot reach decode_request (&str): the byte seam refuses
    // it as InvalidData, never lossy-parses. Valid bytes still decode.
    let err = corpus_pipeline_bytes(&[b'{', 0xFF, 0xFE, b'}']).expect_err("invalid UTF-8");
    assert!(err.contains("UTF-8"), "{err}");
    let err = corpus_pipeline_bytes(b"{\"cmd\":\"ping\",\"x\":\"\xc3\x28\"}")
        .expect_err("truncated UTF-8 sequence");
    assert!(err.contains("UTF-8"), "{err}");
    assert!(matches!(
        corpus_pipeline_bytes(br#"{"cmd":"ping","v":1}"#),
        Ok(IpcCommand::Ping)
    ));
}

#[test]
fn corpus_hostile_url_and_filename_hints_reach_sanitize_without_panic() {
    // Boundary note: decode+sanitize deliberately do not rewrite url/filename.
    // Userinfo stripping, fragment dropping, scheme checks and Windows
    // filename sanitizing happen in `add_download_inner` / filename
    // resolution downstream (not reached here — no engine fixture in the IPC
    // harness). This pins that hostile shapes arrive intact and inert for
    // that downstream boundary; sanitize still strips the engine-internal
    // fields. The " (9999999999)" suffix is a u32-overflow counter there and
    // falls back to counter 1 (split_existing_suffix), never a panic.
    match corpus_pipeline_line(
        r#"{"cmd":"add_download","v":1,"url":"https://user:pass@example.com/a.zip#frag","filename":"a (9999999999)\u0001\u001f.zip","target_dir":"C:\\evil","expected_sha256":"aa","force_duplicate":true}"#,
    ) {
        Ok(IpcCommand::AddDownload(req)) => {
            assert_eq!(req.url, "https://user:pass@example.com/a.zip#frag");
            assert_eq!(
                req.filename.as_deref(),
                Some("a (9999999999)\u{1}\u{1f}.zip")
            );
            assert!(req.target_dir.is_none(), "target_dir must be stripped");
            assert!(
                req.expected_sha256.is_none(),
                "expected_sha256 must be stripped"
            );
            assert!(!req.force_duplicate, "force_duplicate must be cleared");
        }
        other => panic!("unexpected {other:?}"),
    }

    // Counter-shaped filename hints at and past the u32 boundary stay inert.
    for name in [
        "a (4294967295).zip",
        "a (4294967296).zip",
        "a (9999999999).zip",
        "a (((1))).zip",
    ] {
        let line = format!(
            r#"{{"cmd":"add_download","v":1,"url":"https://example.com/a.zip","filename":"{name}"}}"#
        );
        assert!(
            matches!(corpus_pipeline_line(&line), Ok(IpcCommand::AddDownload(_))),
            "{name}"
        );
    }

    // A raw (unescaped) control char inside a JSON string is invalid JSON.
    let raw = format!(
        "{{\"cmd\":\"add_download\",\"v\":1,\"url\":\"https://example.com/a.zip\",\"filename\":\"a{}.zip\"}}",
        '\u{1}'
    );
    assert!(
        corpus_pipeline_line(&raw).is_err(),
        "raw control char must be refused"
    );
}
