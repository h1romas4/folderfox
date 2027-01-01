//! Tests of the cloud account store.

#[cfg(test)]
mod secret_tests {
    use super::super::*;
    use core::prelude::v1::test;

    #[test]
    fn foreign_keychain_token_never_becomes_a_password() {
        assert!(unprotect_from_disk("b", "folderfox-keychain:a").is_err());
        #[cfg(not(target_os = "macos"))]
        assert!(unprotect_from_disk("a", "folderfox-keychain:a").is_err());
        assert_eq!(unprotect_from_disk("a", "").unwrap(), "");
    }

    #[test]
    fn a_silent_keychain_does_not_wipe_stored_secrets() {
        let down = |_: &str| Err("keychain is locked".to_string());
        let up = |_: &str| Ok("secret-tool:a".to_string());
        let kept = SecretOnDisk::Keep("secret-tool:a".into());
        // The password was read earlier and was not changed, but cannot be re-stored now.
        assert_eq!(secret_on_disk("pw", Some("secret-tool:a"), false, down), kept);
        // It could not be read, whether or not the keychain answers by now.
        assert_eq!(secret_on_disk("", Some("secret-tool:a"), false, down), kept);
        assert_eq!(secret_on_disk("", Some("secret-tool:a"), false, up), kept);
        // A new account has nothing stored; its password never goes to the file.
        assert_eq!(secret_on_disk("pw", None, true, down), SecretOnDisk::SessionOnly);
        assert_eq!(secret_on_disk("pw", Some(""), true, down), SecretOnDisk::SessionOnly);
        assert_eq!(secret_on_disk("pw", None, true, up), SecretOnDisk::Token("secret-tool:a".into()));
        // An account without a password on disk stays empty without clearing any session secret.
        assert_eq!(secret_on_disk("", None, false, down), SecretOnDisk::KeepEmpty);
    }

    #[test]
    fn changed_password_uses_session_fallback_and_warns_when_keychain_fails() {
        let down = |_: &str| Err("keychain is locked".to_string());
        // Editing an existing account's password while the keychain rejects writes
        // must keep the old disk reference AND signal a session-only fallback warning.
        assert_eq!(
            secret_on_disk("new-pw", Some("secret-tool:a"), true, down),
            SecretOnDisk::KeepSessionFallback("secret-tool:a".into())
        );

        // The session fallback secret must override a stale keychain password on reload.
        let id = "test-session-override-p1-4";
        session_secret_set(id, "new-pw");
        set_locked(id, true);
        let profiles = CloudProfiles {
            profiles: vec![CloudProfile {
                id: id.into(),
                name: "Cloud".into(),
                kind: CloudKind::Nextcloud,
                endpoint: "https://cloud.example".into(),
                username: "alice".into(),
                secret: "stale-old-pw".into(),
                root_path: String::new(),
                insecure_tls: false,
                key_file: String::new(),
                jumps: Vec::new(),
            }],
        };
        let (profiles, had_err) = unlock_profiles(profiles, None);
        assert!(!had_err);
        assert_eq!(profiles.find(id).unwrap().secret, "new-pw");
        assert!(!is_locked(id));
        session_secret_clear(id);
    }

    fn profile(id: &str, secret: &str) -> CloudProfile {
        CloudProfile {
            id: id.into(),
            name: format!("Cloud {id}"),
            kind: CloudKind::WebDav,
            endpoint: "https://cloud.example".into(),
            username: "alice".into(),
            secret: secret.into(),
            root_path: String::new(),
            insecure_tls: false,
            key_file: String::new(),
            jumps: Vec::new(),
        }
    }

    #[test]
    fn kept_unlocked_secret_stays_in_session_when_keychain_fails() {
        let id = "test-keep-unlocked-a-p1-4";
        let sibling = "test-keep-unlocked-b-p1-4";
        session_secret_clear(id);
        session_secret_clear(sibling);
        set_locked(id, false);
        set_locked(sibling, false);

        // Both accounts were unlocked earlier in this session; clouds.json holds
        // their keychain references, and the keychain rejects re-protecting now.
        let stored = CloudProfiles {
            profiles: vec![profile(id, "secret-tool:a"), profile(sibling, "secret-tool:b")],
        };
        let mut to_save = CloudProfiles {
            profiles: vec![profile(id, "pw-a"), profile(sibling, "pw-b")],
        };
        let (updates, unsaved) = plan_profile_secrets(&mut to_save, &stored, &HashSet::new(), |_, _| {
            Err("keychain is locked".to_string())
        });
        assert!(unsaved.is_empty());
        assert_eq!(to_save.find(id).unwrap().secret, "secret-tool:a");
        assert_eq!(to_save.find(sibling).unwrap().secret, "secret-tool:b");
        apply_session_updates(updates);

        // A later reload finds the keychain locked and returns empty secrets for
        // both sibling accounts; the session copies win and keep them unlocked.
        let reloaded = CloudProfiles {
            profiles: vec![profile(id, ""), profile(sibling, "")],
        };
        set_locked(id, true);
        set_locked(sibling, true);
        let (reloaded, had_err) = unlock_profiles(reloaded, None);
        assert!(!had_err);
        assert_eq!(reloaded.find(id).unwrap().secret, "pw-a");
        assert_eq!(reloaded.find(sibling).unwrap().secret, "pw-b");
        assert!(!is_locked(id));
        assert!(!is_locked(sibling));

        // A stale window saving with an older password for `sibling` must not
        // overwrite a newer session fallback secret already stored in memory.
        session_secret_set(sibling, "newer-pw-b");
        let mut stale = CloudProfiles {
            profiles: vec![profile(sibling, "old-stale-pw-b")],
        };
        let (stale_updates, _) = plan_profile_secrets(&mut stale, &stored, &HashSet::new(), |_, _| {
            Err("keychain is locked".to_string())
        });
        apply_session_updates(stale_updates);
        assert_eq!(session_secret_get(sibling).as_deref(), Some("newer-pw-b"));

        session_secret_clear(id);
        session_secret_clear(sibling);
    }
}

#[cfg(test)]
mod evict_tests {
    use super::super::*;
    use core::prelude::v1::test;

    fn profile(endpoint: &str, username: &str) -> CloudProfile {
        CloudProfile {
            id: "acc-sftp".into(),
            name: "SFTP".into(),
            kind: CloudKind::Sftp,
            endpoint: endpoint.into(),
            username: username.into(),
            secret: String::new(),
            root_path: String::new(),
            insecure_tls: false,
            key_file: String::new(),
            jumps: Vec::new(),
        }
    }

    fn host(alias: &str, hostname: &str, user: Option<&str>, port: Option<u16>) -> crate::sshconfig::SshHost {
        crate::sshconfig::SshHost {
            alias: alias.into(),
            hostname: hostname.into(),
            user: user.map(str::to_string),
            port,
            identity_file: None,
            has_extra: false,
            needs_proxy: false,
            jump: None,
        }
    }

    #[test]
    fn evict_targets_include_resolved_ssh_alias_only_when_it_changes() {
        let p = profile("prod", "");
        let hosts = vec![host("prod", "10.0.0.5", Some("deploy"), Some(2222))];
        let targets = evict_targets_for_sftp(&p, &hosts);
        assert_eq!(targets.len(), 2);
        assert_eq!(targets[0].endpoint, "prod");
        assert_eq!(targets[1].endpoint, "10.0.0.5:2222");
        assert_eq!(targets[1].username, "deploy");

        // An alias that resolves to the same endpoint and username adds no extra target.
        let resolved = profile("10.0.0.5:22", "bob");
        let same = vec![host("10.0.0.5", "10.0.0.5", Some("deploy"), Some(22))];
        assert_eq!(evict_targets_for_sftp(&resolved, &same).len(), 1);
        // A non-matching alias adds nothing either.
        assert_eq!(evict_targets_for_sftp(&p, &[host("other", "10.0.0.9", None, None)]).len(), 1);

        // Non-SFTP profiles never consult SSH config aliases.
        let mut nc = p.clone();
        nc.kind = CloudKind::Nextcloud;
        assert_eq!(evict_targets_for_sftp(&nc, &hosts).len(), 1);
    }

    #[test]
    fn session_secret_skips_keychain_and_never_flickers_locked() {
        let id = "session-secret-test-id";
        let mut profiles = CloudProfiles::default();
        profiles.profiles.push(CloudProfile {
            id: id.into(),
            name: "Test".into(),
            kind: CloudKind::WebDav,
            endpoint: "https://example.invalid".into(),
            username: "u".into(),
            secret: "not-a-valid-keychain-blob".into(),
            root_path: String::new(),
            insecure_tls: false,
            key_file: String::new(),
            jumps: Vec::new(),
        });
        session_secret_set(id, "live-session-pw");
        let (unlocked, had_err) = unlock_profiles(profiles, None);
        session_secret_clear(id);
        assert!(!had_err, "session secret must prevent unlock failure from disabling cache");
        assert_eq!(unlocked.profiles[0].secret, "live-session-pw");
        assert!(!is_locked(id));
    }
}

#[cfg(test)]
mod light_cache_tests {
    use super::super::*;
    use core::prelude::v1::test;

    #[test]
    fn stale_refresh_does_not_overwrite_after_invalidation_and_guard_resets() {
        invalidate_light_cache();
        let gen_before = LIGHT_CACHE_GEN.load(std::sync::atomic::Ordering::Acquire);
        // Simulate save_profiles invalidating while a background refresh is mid-flight.
        invalidate_light_cache();
        assert!(
            !commit_light_refresh(gen_before, CloudProfiles::default(), None),
            "stale background refresh must be discarded after invalidation"
        );
        assert!(LIGHT_PROFILES_CACHE.lock().unwrap().is_none());

        // Verify current generation commits cleanly.
        let gen_now = LIGHT_CACHE_GEN.load(std::sync::atomic::Ordering::Acquire);
        assert!(commit_light_refresh(gen_now, CloudProfiles::default(), None));
        assert!(LIGHT_PROFILES_CACHE.lock().unwrap().is_some());
        invalidate_light_cache();

        // Verify RAII guard clears LIGHT_REFRESHING even on unwind.
        LIGHT_REFRESHING.store(true, std::sync::atomic::Ordering::Release);
        let _ = std::panic::catch_unwind(|| {
            let _guard = ResetRefreshing;
            panic!("simulated panic in refresh thread");
        });
        assert!(!LIGHT_REFRESHING.load(std::sync::atomic::Ordering::Acquire));
    }
}

#[cfg(test)]
mod profile_race_tests {
    use super::super::*;
    use core::prelude::v1::test;

    fn p(id: &str, name: &str, secret: &str) -> CloudProfile {
        CloudProfile {
            id: id.into(),
            name: name.into(),
            kind: CloudKind::WebDav,
            endpoint: "https://cloud.example".into(),
            username: "alice".into(),
            secret: secret.into(),
            root_path: String::new(),
            insecure_tls: false,
            key_file: String::new(),
            jumps: Vec::new(),
        }
    }

    fn tokenize(_: &str, secret: &str) -> Result<String, String> {
        Ok(format!("tok:{secret}"))
    }

    fn read(file: &std::path::Path) -> CloudProfiles {
        crate::util::load_json_resilient(file)
    }

    #[test]
    fn stale_add_and_edit_preserve_profiles_from_other_windows() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("clouds.json");
        let a = p("race-a", "A", "tok:a");
        let b_old = p("race-b", "B old", "tok:b");
        crate::util::write_json_atomic(&file, &CloudProfiles { profiles: vec![a, b_old] }, true).unwrap();

        // This window's snapshot does not know about profile A added elsewhere.
        let stale = CloudProfiles { profiles: vec![p("race-b", "B old", "b-secret")] };
        assert!(stale.find("race-a").is_none());

        let mut b_new = p("race-b", "B new", "b-secret-new");
        b_new.endpoint = "https://new.example".into();
        let changed: HashSet<String> = ["race-b".to_string()].into_iter().collect();
        let edited = mutate_profiles_in(
            &file,
            ProfileUpdate::Update {
                profile: b_new,
                expected_disk: p("race-b", "B old", "tok:b"),
                expected_secret_gen: secret_gen_of("race-b"),
            },
            &changed,
            tokenize,
        )
        .unwrap();
        assert_eq!(edited.saved_id.as_deref(), Some("race-b"));
        let after_edit = read(&file);
        let kept_a = after_edit.find("race-a").expect("profile A must survive an edit in another window");
        assert_eq!((kept_a.name.as_str(), kept_a.secret.as_str()), ("A", "tok:a"));
        let edited_b = after_edit.find("race-b").unwrap();
        assert_eq!(edited_b.name, "B new");
        assert_eq!(edited_b.secret, "tok:b-secret-new");

        // Adding profile B from a stale snapshot that still lacks A keeps A.
        let c = p("race-c", "C", "c-secret");
        let added = mutate_profiles_in(
            &file,
            ProfileUpdate::Insert(c),
            &["race-c".to_string()].into_iter().collect(),
            tokenize,
        )
        .unwrap();
        assert!(added.unsaved.is_empty());
        assert_eq!(added.saved_id.as_deref(), Some("race-c"));
        let after_add = read(&file);
        assert_eq!(after_add.find("race-a").unwrap().secret, "tok:a");
        assert!(after_add.find("race-b").is_some());
        assert_eq!(after_add.find("race-c").unwrap().secret, "tok:c-secret");
    }

    #[test]
    fn stale_disconnect_preserves_profiles_from_other_windows() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("clouds.json");
        let a = p("race-drop-a", "A", "tok:a");
        let b = p("race-drop-b", "B", "tok:b");
        crate::util::write_json_atomic(&file, &CloudProfiles { profiles: vec![a.clone(), b] }, true).unwrap();

        // A stale snapshot has A but not the profile B saved by another window.
        let stale = CloudProfiles { profiles: vec![a] };
        assert!(stale.find("race-drop-b").is_none());

        let removed = mutate_profiles_in(
            &file,
            ProfileUpdate::Remove("race-drop-a".into()),
            &HashSet::new(),
            tokenize,
        )
        .unwrap();
        assert_eq!(removed.removed.as_ref().map(|p| p.id.as_str()), Some("race-drop-a"));
        let after = read(&file);
        assert!(after.find("race-drop-a").is_none());
        let kept_b = after.find("race-drop-b").expect("profile B must survive a disconnect in another window");
        assert_eq!((kept_b.name.as_str(), kept_b.secret.as_str()), ("B", "tok:b"));
    }

    #[test]
    fn unchanged_password_edit_detects_concurrent_conflict_and_preserves_session_secret() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("clouds.json");
        // Initial profile on disk.
        let initial = p("acc-conflict", "Old name", "tok:old-pw");
        crate::util::write_json_atomic(&file, &CloudProfiles { profiles: vec![initial.clone()] }, true).unwrap();
        let gen_at_load = secret_gen_of("acc-conflict");
        session_secret_clear("acc-conflict");

        // Window 1 changes BOTH endpoint and password.
        let mut w1 = p("acc-conflict", "Old name", "new-pw");
        w1.endpoint = "https://new-server.example".into();
        let w1_changed: HashSet<String> = ["acc-conflict".to_string()].into_iter().collect();
        mutate_profiles_in(
            &file,
            ProfileUpdate::Update {
                profile: w1,
                expected_disk: initial.clone(),
                expected_secret_gen: gen_at_load,
            },
            &w1_changed,
            tokenize,
        )
        .unwrap();

        // Window 2 still holds the old snapshot (old endpoint), edits only name
        // and tries to save: must fail with conflict rather than pairing the
        // old endpoint with Window 1's new password.
        let stale_edit = p("acc-conflict", "Renamed", "");
        let mut protect_called = false;
        let conflict = mutate_profiles_in(
            &file,
            ProfileUpdate::Update {
                profile: stale_edit,
                expected_disk: initial,
                expected_secret_gen: gen_at_load,
            },
            &HashSet::new(),
            |_, _| {
                protect_called = true;
                Ok("tok:stale".into())
            },
        );
        assert!(conflict.is_err(), "conflicting stale edit must be rejected");
        assert!(!protect_called, "conflicting edit must not call protect()");
        let after = read(&file);
        let acc = after.find("acc-conflict").unwrap();
        assert_eq!(acc.endpoint, "https://new-server.example");
        assert_eq!(acc.secret, "tok:new-pw");

        // Session-only secret (empty on disk) must NOT be cleared when editing
        // without changing the password.
        let mem_only = p("acc-mem", "Mem", "");
        crate::util::write_json_atomic(&file, &CloudProfiles { profiles: vec![mem_only.clone()] }, true).unwrap();
        session_secret_set("acc-mem", "live-session-pw");
        let mem_edit = p("acc-mem", "Mem Renamed", "");
        mutate_profiles_in(
            &file,
            ProfileUpdate::Update {
                profile: mem_edit,
                expected_disk: mem_only,
                expected_secret_gen: secret_gen_of("acc-mem"),
            },
            &HashSet::new(),
            tokenize,
        )
        .unwrap();
        assert_eq!(session_secret_get("acc-mem").as_deref(), Some("live-session-pw"));
        session_secret_clear("acc-mem");
    }

    #[test]
    fn duplicate_insert_id_is_disambiguated_and_corrupt_file_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("clouds.json");
        let first = p("cloud-1", "First", "pw1");
        let second = p("cloud-1", "Second", "pw2");
        let c1: HashSet<String> = ["cloud-1".to_string()].into_iter().collect();
        let m1 = mutate_profiles_in(&file, ProfileUpdate::Insert(first), &c1, tokenize).unwrap();
        let m2 = mutate_profiles_in(&file, ProfileUpdate::Insert(second), &c1, tokenize).unwrap();
        assert_eq!(m1.saved_id.as_deref(), Some("cloud-1"));
        assert_eq!(m2.saved_id.as_deref(), Some("cloud-1-1"));
        let after = read(&file);
        assert_eq!(after.profiles.len(), 2);
        assert_eq!(after.find("cloud-1").unwrap().name, "First");
        let other = after.find("cloud-1-1").unwrap();
        assert_eq!(other.name, "Second");
        assert_eq!(other.secret, "tok:pw2");

        // Corrupt clouds.json must remain untouched by read-only loads and fail
        // closed on subsequent mutations.
        std::fs::write(&file, b"{not valid json").unwrap();
        assert!(load_profiles_read_only(&file).profiles.is_empty());
        assert!(file.exists(), "read-only load must not quarantine clouds.json");
        assert!(mutate_profiles_in(&file, ProfileUpdate::Remove("cloud-1".into()), &HashSet::new(), tokenize).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), b"{not valid json");
    }
}
