//! Self-hosted Clouds (Nextcloud, WebDAV, Immich, Cloudreve) & FTP: the
//! account store (`clouds.json` + keychain) and the dialog that adds, edits,
//! tests and removes accounts. Browsing happens in the file pane (`cloud_vfs`).

use crate::design::{inline_error_banner, modal_footer, modal_header};
use crate::ui::{ButtonA11y as _, CenteredDialog as _, ResizableSpec};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use folderfox_cloud::{CloudKind, CloudProfile, CloudProfiles};
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::cloud_store::*;
use crate::i18n::{tr, trf};
use std::collections::HashSet;

/// Called with the start of an account to show it in the file pane.
pub type OpenAccount = Rc<dyn Fn(PathBuf, &mut Window, &mut App)>;

/// The "add / remove accounts" dialog. Clicking an account closes it and
/// calls `on_open` with the account's `cloud://` location.
pub fn open(on_open: OpenAccount, window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| CloudModal::new(on_open, window, cx));
    window.open_resizable_centered(cx, ResizableSpec::design(700., 560., 520., 360.), move |dialog, _, cx| {
        dialog
            .title(modal_header(
                Lucide::Cloud,
                tr("Облака и серверы"),
                Some(tr("Подключённые облака и сетевые папки.").into()),
                cx,
            ))
            .child(view.clone())
            .footer(
                modal_footer(cx).child(div().flex_1()).child(
                    Button::new("cclose")
                        .small()
                        .label(tr("Закрыть"))
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                ),
            )
    });
}

struct CloudModal {
    on_open: OpenAccount,
    profiles: CloudProfiles,
    /// Exact raw on-disk snapshot from the last load/save, used for optimistic
    /// conflict detection when saving an edit.
    disk_profiles: CloudProfiles,
    /// In-process secret generations at the time of the last load/save.
    secret_gens: std::collections::HashMap<String, u64>,
    /// Full profiles (with secrets) are still loading in the background.
    loaded: bool,
    /// A save is running in the background.
    saving: bool,
    /// The saved profile being edited in the form, if any.
    editing_id: Option<String>,
    /// Disk snapshot and secret generation captured when `start_edit` populated
    /// the form. Never silently fast-forwarded on conflict or unrelated
    /// disconnects, so retrying Save with stale form fields cannot bypass
    /// conflict detection.
    edit_baseline: Option<(CloudProfile, u64)>,
    /// A connection test is running in the background.
    testing: bool,
    /// Generation of the running test; stale results are discarded.
    test_gen: u64,
    test_status: Option<Result<String, String>>,
    error: Option<String>,
    new_kind: CloudKind,
    new_insecure_tls: bool,
    name_in: Entity<InputState>,
    url_in: Entity<InputState>,
    user_in: Entity<InputState>,
    secret_in: Entity<InputState>,
    key_in: Entity<InputState>,
    ssh_hosts: Vec<crate::sshconfig::SshHost>,
    _subs: Vec<Subscription>,
}

fn url_placeholder(kind: CloudKind) -> &'static str {
    match kind {
        CloudKind::Nextcloud => "https://cloud.example.com/remote.php/dav/files/user",
        CloudKind::WebDav => "https://dav.example.com/files",
        CloudKind::Immich => "https://immich.example.com",
        CloudKind::Cloudreve => "https://drive.example.com",
        CloudKind::Sftp => "host:22 / ssh-alias",
        CloudKind::S3 => "https://s3.example.com/bucket",
        CloudKind::Ftp => "ftps://host:21",
    }
}

/// Updates the profile `id` in place with `updated`, keeping its `id`. With
/// `keep_secret_if_empty`, an empty `updated.secret` keeps the saved secret.
/// Returns `false` without changing anything when `id` is unknown.
fn apply_edit_profile(profiles: &mut CloudProfiles, id: &str, updated: CloudProfile, keep_secret_if_empty: bool) -> bool {
    let Some(slot) = profiles.profiles.iter_mut().find(|p| p.id == id) else {
        return false;
    };
    let mut next = updated;
    next.id = id.to_string();
    if keep_secret_if_empty && next.secret.is_empty() {
        next.secret = slot.secret.clone();
    }
    *slot = next;
    true
}

/// Path listed to probe connectivity and authentication for `kind`.
/// Immich returns four static virtual folders for `""` without hitting the
/// network, so `"Albums"` is used to perform a real authenticated request.
fn test_probe_path(kind: CloudKind) -> &'static str {
    match kind {
        CloudKind::Immich => "Albums",
        _ => "",
    }
}

/// Connects to `profile` and lists its probe path. Blocks; call off the UI thread.
fn test_profile_blocking(profile: &CloudProfile) -> Result<(), String> {
    let profile = crate::cloud_vfs::usable(profile.clone())?;
    folderfox_cloud::list(&profile, test_probe_path(profile.kind)).map(|_| ())
}

impl CloudModal {
    fn new(on_open: OpenAccount, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name_in = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Название (напр. Мой Immich)")));
        let url_in = cx.new(|cx| InputState::new(window, cx).placeholder(url_placeholder(CloudKind::Nextcloud)));
        let user_in = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Логин или email")));
        let secret_in = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Пароль / API-ключ")).masked(true));
        let key_in = cx.new(|cx| InputState::new(window, cx).placeholder(tr("SFTP: файл приватного ключа (необязательно)")));
        let mut subs = Vec::with_capacity(5);
        for input in [&name_in, &url_in, &user_in, &secret_in, &key_in] {
            subs.push(cx.subscribe(input, |this, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) && (this.testing || this.test_status.is_some()) {
                    this.invalidate_test();
                    cx.notify();
                }
            }));
        }
        // Show the account list immediately, then unlock secrets off the UI thread.
        let light = load_profiles_light();
        cx.spawn(async move |this, cx| {
            let (full, raw, gens) = cx.background_executor().spawn(async { load_profiles_snapshot() }).await;
            let _ = this.update(cx, |this, cx| {
                if !this.loaded {
                    this.profiles = full;
                    this.disk_profiles = raw;
                    this.secret_gens = gens;
                    this.loaded = true;
                    cx.notify();
                }
            });
        })
        .detach();
        Self {
            on_open,
            profiles: light.clone(),
            disk_profiles: light,
            secret_gens: std::collections::HashMap::new(),
            loaded: false,
            saving: false,
            editing_id: None,
            edit_baseline: None,
            testing: false,
            test_gen: 0,
            test_status: None,
            error: None,
            new_kind: CloudKind::Nextcloud,
            new_insecure_tls: false,
            name_in,
            url_in,
            user_in,
            secret_in,
            key_in,
            ssh_hosts: crate::sshconfig::hosts().into_iter().take(24).collect(),
            _subs: subs,
        }
    }

    fn effective_kind(&self, cx: &App) -> CloudKind {
        let ftp_enabled = crate::settings::General::get(cx).ui.feat_ftp;
        if !ftp_enabled && self.new_kind == CloudKind::Ftp && self.editing_id.is_none() {
            CloudKind::Nextcloud
        } else {
            self.new_kind
        }
    }

    fn form_profile(&self, id: String, existing: Option<&CloudProfile>, cx: &App) -> Result<CloudProfile, String> {
        let kind = self.effective_kind(cx);
        let name = self.name_in.read(cx).value().trim().to_string();
        let endpoint = self.url_in.read(cx).value().trim().to_string();
        if name.is_empty() || endpoint.is_empty() {
            return Err(tr("Укажите название и URL сервера.").to_string());
        }
        let mut secret = self.secret_in.read(cx).value().trim().to_string();
        if secret.is_empty()
            && let Some(old) = existing
        {
            secret = old.secret.clone();
        }
        Ok(CloudProfile {
            id,
            name,
            kind,
            endpoint,
            username: self.user_in.read(cx).value().trim().to_string(),
            secret,
            root_path: existing.map(|p| p.root_path.clone()).unwrap_or_default(),
            insecure_tls: kind == CloudKind::Immich && self.new_insecure_tls,
            key_file: if kind == CloudKind::Sftp {
                self.key_in.read(cx).value().trim().to_string()
            } else {
                String::new()
            },
            jumps: if kind == CloudKind::Sftp {
                existing.map(|p| p.jumps.clone()).unwrap_or_default()
            } else {
                Vec::new()
            },
        })
    }

    fn clear_fields(&mut self, window: &mut Window, cx: &mut Context<Self>, reset_kind: bool) {
        self.name_in.update(cx, |i, cx| i.set_value("", window, cx));
        self.url_in.update(cx, |i, cx| i.set_value("", window, cx));
        self.user_in.update(cx, |i, cx| i.set_value("", window, cx));
        self.secret_in.update(cx, |i, cx| i.set_value("", window, cx));
        self.key_in.update(cx, |i, cx| i.set_value("", window, cx));
        self.secret_in.update(cx, |i, cx| i.set_placeholder(tr("Пароль / API-ключ"), window, cx));
        self.new_insecure_tls = false;
        if reset_kind {
            self.new_kind = CloudKind::Nextcloud;
            self.url_in.update(cx, |i, cx| i.set_placeholder(url_placeholder(CloudKind::Nextcloud), window, cx));
        }
    }

    fn invalidate_test(&mut self) {
        self.test_gen = self.test_gen.wrapping_add(1);
        self.testing = false;
        self.test_status = None;
    }

    fn start_edit(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.profiles.find(id).cloned() else { return };
        self.editing_id = Some(id.to_string());
        self.edit_baseline = self
            .disk_profiles
            .find(id)
            .cloned()
            .map(|disk| (disk, self.secret_gens.get(id).copied().unwrap_or(0)));
        self.new_kind = p.kind;
        self.new_insecure_tls = p.insecure_tls;
        self.name_in.update(cx, |i, cx| i.set_value(p.name.clone(), window, cx));
        self.url_in.update(cx, |i, cx| {
            i.set_value(p.endpoint.clone(), window, cx);
            i.set_placeholder(url_placeholder(p.kind), window, cx);
        });
        self.user_in.update(cx, |i, cx| i.set_value(p.username.clone(), window, cx));
        self.secret_in.update(cx, |i, cx| {
            i.set_value("", window, cx);
            i.set_placeholder(tr("Оставьте пустым, чтобы не менять"), window, cx);
        });
        self.key_in.update(cx, |i, cx| i.set_value(p.key_file.clone(), window, cx));
        self.error = None;
        self.invalidate_test();
        cx.notify();
    }

    fn cancel_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing_id = None;
        self.edit_baseline = None;
        self.clear_fields(window, cx, true);
        self.error = None;
        self.invalidate_test();
        cx.notify();
    }

    fn save_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.loaded || self.saving {
            return;
        }
        let password_changed = !self.secret_in.read(cx).value().trim().is_empty();
        let (profile, editing, old_profile) = if let Some(edit_id) = self.editing_id.clone() {
            let Some(existing) = self.profiles.find(&edit_id).cloned() else {
                self.error = Some(trf("Облако «{}» не найдено", &[&edit_id]));
                cx.notify();
                return;
            };
            match self.form_profile(edit_id.clone(), Some(&existing), cx) {
                Ok(p) => (p, Some(edit_id), Some(existing)),
                Err(e) => {
                    self.error = Some(e);
                    cx.notify();
                    return;
                }
            }
        } else {
            static NEW_ID_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0);
            let seq = NEW_ID_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let id = format!("cloud-{ts}-{seq}");
            match self.form_profile(id, None, cx) {
                Ok(p) => (p, None, None),
                Err(e) => {
                    self.error = Some(e);
                    cx.notify();
                    return;
                }
            }
        };
        let edited_id = profile.id.clone();
        let was_edit = editing.is_some();
        let edit_baseline = if was_edit {
            let Some(baseline) = self.edit_baseline.clone() else {
                self.error = Some(tr("Профиль был изменён в другом окне. Обновите данные и сохраните снова.").to_string());
                cx.notify();
                return;
            };
            Some(baseline)
        } else {
            None
        };
        let mut saved_profile = profile.clone();
        if was_edit && !password_changed {
            // Do not send this window's stale decrypted secret back to disk or
            // session fallback; keep whatever another window most recently saved.
            saved_profile.secret.clear();
        }
        let mut changed_secrets = HashSet::new();
        if password_changed {
            changed_secrets.insert(edited_id.clone());
        }
        let previous = self.profiles.clone();
        if was_edit {
            if !apply_edit_profile(&mut self.profiles, &edited_id, profile, true) {
                self.error = Some(trf("Облако «{}» не найдено", &[&edited_id]));
                cx.notify();
                return;
            }
        } else {
            self.profiles.upsert(profile);
        }
        self.error = None;
        self.saving = true;
        self.invalidate_test();
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let saved = save_profile_blocking(&saved_profile, edit_baseline, &changed_secrets);
                    if let Ok(ref mutation) = saved
                        && was_edit
                    {
                        if let Some(old) = old_profile {
                            evict_profile_credentials(&old);
                        }
                        if let Some(ref real_id) = mutation.saved_id {
                            crate::cloud_vfs::mark_dirty_accounts(std::slice::from_ref(real_id));
                        }
                    }
                    let snapshot = load_profiles_snapshot();
                    (saved, snapshot)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.saving = false;
                let (saved, (fresh_full, fresh_raw, fresh_gens)) = result;
                match saved {
                    Ok(mutation) => {
                        this.profiles = fresh_full;
                        this.disk_profiles = fresh_raw;
                        this.secret_gens = fresh_gens;
                        if !mutation.unsaved.is_empty() {
                            window.push_notification(
                                tr("Пароль/ключ не сохранён: системное хранилище секретов недоступно. Он действует только до закрытия FolderFox."),
                                cx,
                            );
                        }
                        this.editing_id = None;
                        this.edit_baseline = None;
                        this.error = None;
                        this.clear_fields(window, cx, false);
                        this.invalidate_test();
                        cx.refresh_windows();
                    }
                    Err(e) => {
                        if fresh_raw.profiles.is_empty() && !previous.profiles.is_empty() {
                            this.profiles = previous;
                        } else {
                            this.profiles = fresh_full;
                            this.disk_profiles = fresh_raw;
                            this.secret_gens = fresh_gens;
                        }
                        this.error = Some(trf(
                            "Не удалось сохранить список облаков: {}",
                            &[&crate::i18n::say(&e)],
                        ));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn test_connection(&mut self, cx: &mut Context<Self>) {
        if self.saving || self.testing {
            return;
        }
        let candidate = if let Some(edit_id) = self.editing_id.clone() {
            let Some(existing) = self.profiles.find(&edit_id).cloned() else {
                self.error = Some(trf("Облако «{}» не найдено", &[&edit_id]));
                self.test_status = None;
                cx.notify();
                return;
            };
            match self.form_profile(edit_id, Some(&existing), cx) {
                Ok(p) => p,
                Err(e) => {
                    self.error = Some(e);
                    self.test_status = None;
                    cx.notify();
                    return;
                }
            }
        } else {
            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0);
            match self.form_profile(format!("cloud-test-{ts}"), None, cx) {
                Ok(p) => p,
                Err(e) => {
                    self.error = Some(e);
                    self.test_status = None;
                    cx.notify();
                    return;
                }
            }
        };
        self.error = None;
        self.test_gen = self.test_gen.wrapping_add(1);
        let token = self.test_gen;
        self.testing = true;
        self.test_status = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { test_profile_blocking(&candidate) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.test_gen != token {
                    return;
                }
                this.testing = false;
                this.test_status = Some(match result {
                    Ok(()) => Ok(tr("Подключение успешно").to_string()),
                    Err(e) => Err(crate::i18n::say(&e)),
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn disconnect(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.loaded || self.saving {
            return;
        }
        if self.editing_id.as_deref() == Some(id) {
            self.cancel_edit(window, cx);
        }
        let previous = self.profiles.clone();
        if self.profiles.remove(id) {
            let id = id.to_string();
            self.saving = true;
            cx.notify();
            cx.spawn(async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let res = remove_profile_blocking(&id);
                        let snapshot = load_profiles_snapshot();
                        (res, snapshot)
                    })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this.saving = false;
                    let (res, (fresh_full, fresh_raw, fresh_gens)) = result;
                    match res {
                        Ok(warn) => {
                            this.profiles = fresh_full;
                            this.disk_profiles = fresh_raw;
                            this.secret_gens = fresh_gens;
                            if let Some(msg) = warn {
                                this.error = Some(crate::i18n::say(&msg));
                            }
                        }
                        Err(e) => {
                            this.profiles = previous;
                            this.error = Some(trf(
                                "Не удалось сохранить список облаков: {}",
                                &[&crate::i18n::say(&e)],
                            ));
                        }
                    }
                    cx.refresh_windows();
                    cx.notify();
                });
            })
            .detach();
        }
    }
}

impl Render for CloudModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, border, secondary, danger, success, primary) = (
            theme.muted_foreground,
            theme.border,
            theme.secondary,
            theme.danger,
            theme.success,
            theme.primary,
        );

        let ftp_enabled = crate::settings::General::get(cx).ui.feat_ftp;
        let active_kind = self.effective_kind(cx);
        let mut kinds = vec![CloudKind::Nextcloud, CloudKind::Immich, CloudKind::Cloudreve, CloudKind::WebDav];
        if ftp_enabled || active_kind == CloudKind::Ftp {
            kinds.push(CloudKind::Ftp);
        }
        kinds.extend([CloudKind::Sftp, CloudKind::S3]);
        let mut kind_row = h_flex().gap_1().flex_wrap();
        for (i, kind) in kinds.into_iter().enumerate() {
            kind_row = kind_row.child(
                Button::new(("ckind", i))
                    .small()
                    .label(kind.label())
                    .selected(active_kind == kind)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.new_kind = kind;
                        this.invalidate_test();
                        this.url_in.update(cx, |i, cx| i.set_placeholder(url_placeholder(kind), window, cx));
                        cx.notify();
                    })),
            );
        }

        let kind_hint = match active_kind {
            CloudKind::Immich => tr("Immich: URL (https://imm.example.com) + API-ключ (логин пусто) ИЛИ Email + Пароль."),
            CloudKind::Cloudreve => tr("Cloudreve v4: URL сервера + Email и пароль аккаунта (или токен доступа без логина). Для v3 и WebDAV: URL/dav + логин и пароль WebDAV."),
            CloudKind::Sftp => tr("SFTP: сервер (host, host:порт или алиас из ~/.ssh/config) и логин; пароль ИЛИ файл ключа (тогда пароль — это фраза ключа). Без них используются ssh-agent и ключи из ~/.ssh. Ключ сервера проверяется по ~/.ssh/known_hosts. ProxyJump из ~/.ssh/config учитывается."),
            CloudKind::S3 => tr("S3 (Amazon, MinIO, Cloudflare R2, Backblaze B2 и другие): адрес сервера, за ним можно указать бакет и папку — https://s3.example.com/bucket/folder. Логин — это Access key, пароль — Secret key. Без бакета откроется их список."),
            CloudKind::Ftp => tr("Для FTP укажите ftp://host:21 или ftps://host:21 (шифрование), логин и пароль."),
            _ => tr("Укажите URL сервера, логин и пароль (или пароль приложения / токен)."),
        };

        let editing_id = self.editing_id.clone();
        let mut prof_row = h_flex().gap_1p5().flex_wrap();
        for (i, p) in self.profiles.profiles.iter().enumerate() {
            let (id_open, id_edit, id_del, name_del) =
                (p.id.clone(), p.id.clone(), p.id.clone(), p.name.clone());
            prof_row = prof_row.child(
                h_flex()
                    .items_center()
                    .rounded_md()
                    .border_1()
                    .border_color(if editing_id.as_deref() == Some(p.id.as_str()) {
                        primary
                    } else {
                        border
                    })
                    .bg(secondary)
                    .child(
                        Button::new(("cprof", i))
                            .ghost()
                            .xsmall()
                            .label(format!("{} ({})", p.name, p.kind.label()))
                            .tooltip(tr("Открыть в панели"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let on_open = this.on_open.clone();
                                window.close_dialog(cx);
                                on_open(crate::cloud_vfs::root_of(&id_open), window, cx);
                            })),
                    )
                    .child(
                        Button::new(("cedit", i))
                            .ghost()
                            .xsmall()
                            .icon(Lucide::Pencil)
                            .named_tooltip(tr("Изменить"))
                            .disabled(!self.loaded || self.saving || self.testing)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.start_edit(&id_edit, window, cx);
                            })),
                    )
                    .child(
                        Button::new(("cdel", i))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .tooltip(tr("Отключить"))
                            .disabled(!self.loaded || self.saving)
                            .on_click(cx.listener(move |_, _, window, cx| {
                                cx.stop_propagation();
                                let (me, id) = (cx.entity().downgrade(), id_del.clone());
                                ask_remove(&name_del, window, cx, move |window, cx| {
                                    let _ = me.update(cx, |this, cx| this.disconnect(&id, window, cx));
                                });
                            })),
                    ),
            );
        }

        let field_label = |text: &'static str| div().text_xs().text_color(muted).child(tr(text));
        let editing = self.editing_id.is_some();
        let form = v_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .child(kind_row)
            // Name + address on one line, login + secret + Add on the next:
            // every field has a persistent label and stays wide enough for its hint.
            .child(
                h_flex()
                    .gap_2()
                    .items_end()
                    .child(
                        v_flex()
                            .w(crate::ui::s(220.))
                            .flex_shrink_0()
                            .gap_0p5()
                            .child(field_label("Название"))
                            .child(Input::new(&self.name_in)),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(field_label("Адрес"))
                            .child(Input::new(&self.url_in)),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_end()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(field_label("Логин"))
                            .child(Input::new(&self.user_in)),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(field_label("Пароль"))
                            .child(Input::new(&self.secret_in).mask_toggle()),
                    ),
            )
            .when(active_kind == CloudKind::Sftp, |d| d.child(Input::new(&self.key_in)))
            .when(active_kind == CloudKind::Sftp && !self.ssh_hosts.is_empty(), |d| {
                let hosts = self.ssh_hosts.iter().enumerate().map(|(i, h)| {
                    let alias = h.alias.clone();
                    Button::new(("cssh", i)).ghost().xsmall().label(h.alias.clone()).on_click(cx.listener(
                        move |this, _, window, cx| {
                            // The rest of the fields come from the config at every connection.
                            this.url_in.update(cx, |i, cx| i.set_value(alias.clone(), window, cx));
                            if this.name_in.read(cx).value().trim().is_empty() {
                                this.name_in.update(cx, |i, cx| i.set_value(alias.clone(), window, cx));
                            }
                            this.invalidate_test();
                            cx.notify();
                        },
                    ))
                });
                d.child(
                    h_flex()
                        .gap_1()
                        .flex_wrap()
                        .child(div().text_xs().text_color(muted).child(tr("Из ~/.ssh/config:")))
                        .children(hosts),
                )
            })
            .child(div().text_xs().text_color(muted).child(kind_hint))
            .when(active_kind == CloudKind::Ftp, |d| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(danger)
                        .child(tr("Внимание: обычный FTP передаёт логин и пароль без шифрования. Используйте ftps:// или другой протокол.")),
                )
            })
            .when(active_kind == CloudKind::Immich, |d| {
                let on = self.new_insecure_tls;
                d.child(
                    v_flex()
                        .gap_0p5()
                        .child(
                            h_flex()
                                .id("cinsecure-tls")
                                .gap_2()
                                .items_center()
                                .cursor_pointer()
                                .child(Checkbox::new("cinsecure-tls-box").checked(on))
                                .child(div().text_sm().child(tr("Не проверять сертификат (небезопасно)")))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.new_insecure_tls = !this.new_insecure_tls;
                                    this.invalidate_test();
                                    cx.notify();
                                })),
                        )
                        .when(on, |d| {
                            d.child(div().text_xs().text_color(danger).child(tr(
                                "Подлинность сервера не проверяется: возможен перехват ключа/пароля. Включайте только для своего сервера с самоподписанным сертификатом.",
                            )))
                        }),
                )
            });

        // Pinned outside the scroll container so Test/Save/Add buttons stay
        // visible even with a long account list or compact dialog height.
        let actions_bar = v_flex()
            .w_full()
            .flex_shrink_0()
            .gap_2()
            .pt_2()
            .border_t_1()
            .border_color(border)
            .when_some(self.test_status.clone(), |d, status| match status {
                Ok(msg) => d.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .text_xs()
                        .text_color(success)
                        .child(Icon::new(Lucide::Check).size_4().text_color(success))
                        .child(div().min_w_0().child(msg)),
                ),
                Err(msg) => d.child(inline_error_banner(msg, cx)),
            })
            .when_some(self.error.clone(), |d, err| d.child(inline_error_banner(err, cx)))
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1())
                    .when(editing, |d| {
                        d.child(
                            Button::new("ccancel")
                                .label(tr("Отмена"))
                                .disabled(self.saving)
                                .on_click(cx.listener(|this, _, window, cx| this.cancel_edit(window, cx))),
                        )
                    })
                    .child(
                        Button::new("ctest")
                            .label(if self.testing { tr("Проверка…") } else { tr("Проверить соединение") })
                            .disabled(self.saving || self.testing)
                            .on_click(cx.listener(|this, _, _, cx| this.test_connection(cx))),
                    )
                    .child(
                        Button::new("cadd")
                            .primary()
                            .label(if editing { tr("Сохранить") } else { tr("Добавить") })
                            .disabled(!self.loaded || self.saving)
                            .on_click(cx.listener(|this, _, window, cx| this.save_account(window, cx))),
                    ),
            );

        let accounts = if self.profiles.profiles.is_empty() {
            let hint: SharedString = if ftp_enabled {
                tr("Добавьте облако или FTP ниже — оно появится в боковой панели и на Главной и откроется как обычный диск.")
            } else {
                tr("Добавьте облако ниже — оно появится в боковой панели и на Главной и откроется как обычный диск.")
            }
            .into();
            h_flex()
                .w_full()
                .gap_2()
                .items_center()
                .px_3()
                .py_2()
                .rounded_md()
                .border_1()
                .border_color(border)
                .bg(secondary)
                .child(Icon::new(Lucide::Cloud).size_4().flex_shrink_0().text_color(muted))
                .child(div().flex_1().min_w_0().text_xs().text_color(muted).child(hint))
                .into_any_element()
        } else {
            v_flex()
                .w_full()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(tr("Нажмите на облако, чтобы открыть его в панели.")),
                )
                .child(prof_row)
                .into_any_element()
        };
        v_flex()
            .size_full()
            .min_h_0()
            .gap_2()
            .child(
                div()
                    .id("cloud-form-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .gap_3()
                            .child(accounts)
                            .child(div().w_full().border_t_1().border_color(border))
                            .child(form),
                    ),
            )
            .child(actions_bar)
    }
}

/// Asks before an account is forgotten together with its password.
pub fn ask_remove(name: &str, window: &mut Window, cx: &mut App, go: impl Fn(&mut Window, &mut App) + 'static) {
    let (go, text) = (Rc::new(go), trf("Аккаунт «{}» и сохранённый пароль будут удалены. Файлы в облаке останутся.", &[&name]));
    window.open_centered(cx, move |dialog, _, cx| {
        let go = go.clone();
        dialog
            .title(tr("Отключить облако?"))
            .w(crate::ui::s(460.))
            .child(div().child(text.clone()))
            .footer(
                modal_footer(cx).child(div().flex_1()).child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            Button::new("cloud-ask-no")
                                .label(tr("Отмена"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("cloud-ask-yes")
                                .primary()
                                .label(tr("Отключить"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    go(window, cx);
                                }),
                        ),
                ),
            )
    });
}

/// Removes the account after a question; a failure is told in `window`.
pub fn remove_asking(id: String, name: &str, window: &mut Window, cx: &mut App) {
    ask_remove(name, window, cx, move |window, cx| {
        let id = id.clone();
        window
            .spawn(cx, async move |cx| {
                let result = cx.background_executor().spawn(async move { remove_profile_blocking(&id) }).await;
                match result {
                    Ok(warn) => {
                        let _ = cx.update(|window, cx| {
                            cx.refresh_windows();
                            if let Some(msg) = warn {
                                window.push_notification(crate::i18n::say(&msg), cx);
                            }
                        });
                    }
                    Err(e) => {
                        let msg = trf("Не удалось сохранить список облаков: {}", &[&crate::i18n::say(&e)]);
                        let _ = cx.update(|window, cx| window.push_notification(msg, cx));
                    }
                }
            })
            .detach();
    });
}

/// Asks whether to trust the key of an unknown SFTP server (first connect).
/// A changed key never gets here: it is refused outright.
pub fn ask_host_key(req: crate::cloud_vfs::HostKeyRequest, window: &mut Window, cx: &mut App) {
    let q = req.query.clone();
    let reply = Rc::new(std::cell::RefCell::new(Some(req.reply)));
    let (yes, no) = (reply.clone(), reply);
    let body = trf(
        "Сервер {} (порт {}) подключается впервые. Тип ключа: {}. Отпечаток: {}. Сверьте отпечаток с тем, что показывает администратор сервера. Если доверять, ключ будет записан в ~/.ssh/known_hosts.",
        &[&q.host, &q.port, &q.key_type, &q.fingerprint],
    );
    window.open_centered(cx, move |dialog, _, cx| {
        let (yes, no) = (yes.clone(), no.clone());
        dialog
            .title(tr("Доверять ключу SFTP-сервера?"))
            .w(crate::ui::s(520.))
            .child(body.clone())
            // The question can come up while the user is typing elsewhere.
            .on_ok(|_, _, _| false)
            .on_cancel({
                let no = no.clone();
                move |_, _, _| {
                    if let Some(tx) = no.borrow_mut().take() {
                        let _ = tx.send(false);
                    }
                    true
                }
            })
            .footer(
                modal_footer(cx).child(div().flex_1()).child(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .items_center()
                        .child(Button::new("hk-no").label(tr("Отмена")).on_click({
                            let no = no;
                            move |_, window, cx| {
                                if let Some(tx) = no.borrow_mut().take() {
                                    let _ = tx.send(false);
                                }
                                window.close_dialog(cx);
                            }
                        }))
                        .child(
                            Button::new("hk-yes")
                                .primary()
                                .label(tr("Доверять и подключиться"))
                                .on_click(move |_, window, cx| {
                                    if let Some(tx) = yes.borrow_mut().take() {
                                        let _ = tx.send(true);
                                    }
                                    window.close_dialog(cx);
                                }),
                        ),
                ),
            )
    });
}

#[cfg(test)]
#[path = "cloud_ui_tests.rs"]
mod suites;
