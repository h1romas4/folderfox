//! Tests of the cloud account dialog.

#[cfg(test)]
mod profile_edit_tests {
    use super::super::*;
    use core::prelude::v1::test;

    fn sample(id: &str) -> CloudProfile {
        CloudProfile {
            id: id.into(),
            name: "Old".into(),
            kind: CloudKind::Nextcloud,
            endpoint: "https://old.example".into(),
            username: "alice".into(),
            secret: "old-secret".into(),
            root_path: "/old".into(),
            insecure_tls: false,
            key_file: String::new(),
            jumps: Vec::new(),
        }
    }

    #[test]
    fn edit_updates_profile_in_place_without_changing_id_or_duplicating() {
        let mut profiles = CloudProfiles { profiles: vec![sample("a"), sample("b")] };
        let mut updated = sample("ignored-new-id");
        updated.name = "New".into();
        updated.kind = CloudKind::WebDav;
        updated.endpoint = "https://new.example".into();
        updated.username = "bob".into();
        updated.insecure_tls = true;
        updated.secret = "new-secret".into();

        assert!(apply_edit_profile(&mut profiles, "a", updated, true));
        assert_eq!(profiles.profiles.len(), 2);
        let edited = profiles.find("a").expect("edited profile keeps its id");
        assert_eq!(edited.id, "a");
        assert_eq!(edited.name, "New");
        assert_eq!(edited.kind, CloudKind::WebDav);
        assert_eq!(edited.endpoint, "https://new.example");
        assert_eq!(edited.username, "bob");
        assert!(edited.insecure_tls);
        assert_eq!(edited.secret, "new-secret");
        assert_eq!(profiles.find("b").unwrap().name, "Old");
    }

    #[test]
    fn empty_secret_keeps_saved_secret_and_new_secret_replaces_it() {
        let mut profiles = CloudProfiles { profiles: vec![sample("a")] };

        let mut updated = sample("a");
        updated.name = "Renamed".into();
        updated.secret.clear();
        assert!(apply_edit_profile(&mut profiles, "a", updated, true));
        let edited = profiles.find("a").unwrap();
        assert_eq!(edited.name, "Renamed");
        assert_eq!(edited.secret, "old-secret");

        let mut updated = sample("a");
        updated.secret = "brand-new".into();
        assert!(apply_edit_profile(&mut profiles, "a", updated, true));
        assert_eq!(profiles.find("a").unwrap().secret, "brand-new");
    }

    #[test]
    fn unknown_id_returns_false_without_mutating_profiles() {
        let mut profiles = CloudProfiles { profiles: vec![sample("a")] };
        let before = profiles.profiles.clone();
        assert!(!apply_edit_profile(&mut profiles, "missing", sample("missing"), true));
        assert_eq!(profiles.profiles, before);
    }

    #[test]
    fn immich_test_connection_hits_network_and_fails_on_closed_port() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let mut profile = sample("immich-closed");
        profile.kind = CloudKind::Immich;
        profile.endpoint = format!("http://127.0.0.1:{port}");
        profile.username.clear();
        profile.secret = "bad-api-key".into();
        assert_eq!(test_probe_path(CloudKind::Immich), "Albums");
        assert!(
            test_profile_blocking(&profile).is_err(),
            "Immich test connection must hit the network and fail on a closed port"
        );
    }

    #[test]
    fn sftp_test_connection_initializes_host_key_prompt() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let mut profile = sample("sftp-closed");
        profile.kind = CloudKind::Sftp;
        profile.endpoint = format!("127.0.0.1:{port}");
        profile.username = "tester".into();
        profile.secret = "pw".into();
        let res = test_profile_blocking(&profile);
        assert!(res.is_err(), "closed localhost port must fail to connect");
        assert!(
            folderfox_cloud::sftp::has_host_key_prompt(),
            "SFTP test connection must initialize the host-key prompt via cloud_vfs::usable"
        );
    }
}
