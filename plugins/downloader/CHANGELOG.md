# Changelog of the Downloader plugin

The plugin is released apart from FolderFox, by the tag `plugin-downloader-v<version>`.
The section of a version becomes its release notes.
Earlier versions came with FolderFox, see its CHANGELOG.

## [0.5.1] - 2026-12-28

- **Cover art in music files:** when only the sound is downloaded with ffmpeg, the thumbnail of the site (for example the YouTube cover) is embedded into MP3, M4A, Opus and FLAC files as the front cover.

## [0.5.0] - 2026-12-28

- **Audio tracks on video sites:** choose the language track in the menu of the button over a video or in the extension window, and keep it as the default for the next videos. The plugin settings and the "Download by link" dialog also accept a track code. Tracks are listed with yt-dlp for sites that offer several (YouTube multi-language audio and others).
- **Live progress in the extension:** a small progress bar next to the button over a video and in the extension window shows whether the download is queued, how much is done, and when it is done, cancelled or failed.
- **One video, not a playlist by accident:** a video opened from a playlist, or a video page with a playlist link, downloads that video (and not recommendations or the whole list). A pure playlist page takes the video playing there, and only the first item as a last resort, unless "The whole playlist" is switched on.
- **Sound format is selectable:** MP3, M4A (AAC), Opus or FLAC in the plugin settings, the "Download by link" dialog, the extension window and the menu of the button over a video; the last choice is remembered. MP3 is the default; conversion needs ffmpeg, and without it the closest matching format is kept instead of converting.
- **Smoother speed and progress:** the speed is smoothed and progress is sent less often, so the interface jumps less while the speed fluctuates.
- **More reliable downloads:** query-only redirects resolve correctly, oversized tool output cannot forge progress or errors, cancelling stops helper processes, and the browser instructions match the browsers actually found.
- **Replacing a download link restarts cleanly** instead of reusing partial bytes from the previous URL, preventing file corruption when two different files share the same length and ETag/Last-Modified.

## [0.4.3] - 2026-12-12

- **The button over a video takes that video only.** In a feed it sends the link of the video's own card; on a page that is not one video and has no such link it sends what plays, not the page, which yt-dlp read as a list of all its videos.
- **Quality on the button:** ▾ next to it opens a menu (as in the plugin settings, 2160p to 360p, only the sound); the choice is kept for the next videos.
- **The button stays out of the player's way:** a small icon at the middle of the top edge, which opens with its text under the mouse. Its place (top middle, left or right) is chosen in the extension's window.

## [0.4.2] - 2026-12-12

- **The browser gets the new extension after an update** without "Connect the browser": every call of the extension puts out the files of the new version, and the extension shows ↑ on its button and a note with a button to the extensions page, where one press of Reload loads them.
- **No warning in Chrome** about `background.scripts`: Chrome and Edge get a manifest without what only Firefox reads; Firefox loads its copy from the folder `browser-extension-firefox` next to `browser-extension`.

## [0.4.1] - 2026-12-12

- **Videos of sites with a service worker** (Fansly and other Angular sites) are found: such a site sends the player's requests through its own worker, and the browser tells them as belonging to no tab, so the list of the page stayed empty and the button sent only the page. They now count for the tabs of the site.
- **The best quality is taken** when a player loads one playlist per quality (`video_1080.m3u8`, `720p/index.m3u8`) instead of a master list.
- Fansly signs its videos with cookies: turn on "Send the cookies of the site too" in the extension and "Accept cookies from the browser" in the plugin's settings.

## [0.4.0] - 2026-12-12

- **Signed m3u8 playlists** (Fansly and other sites behind CloudFront) download: the signature of the playlist link is now added to every part, as the site's player does. Before, each part answered 403.
