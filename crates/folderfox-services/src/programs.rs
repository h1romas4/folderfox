//! The external programs FolderFox can use: which are here and where to get the
//! others.

/// An external program: name, what it is for, found on this system.
pub struct Tool {
    pub name: &'static str,
    pub purpose: &'static str,
    pub found: bool,
    /// Can be downloaded from the settings.
    pub dep: Option<&'static crate::deps::Dep>,
    /// The version downloaded that way.
    pub ours: Option<String>,
    /// Where else to get it.
    pub site: Option<&'static str>,
}

fn in_path(bin: &str) -> bool {
    crate::util::find_executable(bin).is_some()
}

/// Looks the optional programs up (PATH and a few known places).
pub fn detect() -> Vec<Tool> {
    let t = |name, purpose, found| {
        let dep = crate::deps::by_id(name);
        let site = match name {
            "git" if cfg!(windows) => Some("https://git-scm.com/downloads/win"),
            "Everything" => Some("https://www.voidtools.com/downloads/"),
            _ => None,
        };
        Tool { name, purpose, found, dep, ours: dep.and_then(crate::deps::installed), site }
    };
    let mut v = vec![
        t("libmpv", "видео и музыка в предпросмотре", crate::player::available()),
        t("ffmpeg", "кадры видео и конвертация аудио и видео", in_path("ffmpeg")),
        t("git", "состояние файлов в репозиториях", in_path("git")),
        t("fzf", "нечёткий поиск по папке (Ctrl+E)", crate::everything::fzf_available()),
    ];
    if cfg!(windows) {
        let everything = ["ProgramFiles", "ProgramFiles(x86)"].iter().any(|var| {
            std::env::var_os(var)
                .is_some_and(|p| std::path::Path::new(&p).join("Everything").join("Everything.exe").is_file())
        });
        v.push(t("Everything", "мгновенный поиск по диску (должен быть запущен)", everything));
    } else if cfg!(target_os = "macos") {
        v.push(t("ffprobe", "сведения о видео", in_path("ffprobe")));
    } else {
        v.extend([
            t("ffprobe", "сведения о видео", in_path("ffprobe")),
            t("gio (GVfs)", "сеть, телефоны, корзина через gio", in_path("gio")),
            t("udisksctl (udisks2)", "подключение и извлечение флешек", in_path("udisksctl")),
            t("wl-clipboard / xclip", "общий с другими программами буфер обмена", in_path("wl-copy") || in_path("xclip")),
            t("sshfs", "sftp:// с ключами ssh-agent и ~/.ssh/config", in_path("sshfs")),
            t("plocate / locate", "поиск по диску через индекс", in_path("plocate") || in_path("locate")),
            t("xdg-utils", "открытие файлов и «Открыть с помощью»", in_path("xdg-open") && in_path("xdg-mime")),
        ]);
    }
    v
}
