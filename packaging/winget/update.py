"""Refresh WinGet manifests from the stable GitHub release matching Cargo.toml."""

import hashlib
import json
from pathlib import Path
import re
import tomllib
import urllib.request

HERE = Path(__file__).resolve().parent
REPO = "kitsuneorg/folderfox"


def main():
    with (HERE.parents[1] / "Cargo.toml").open("rb") as source:
        version = tomllib.load(source)["package"]["version"]
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
        raise ValueError("Expected a stable version")
    tag = "v" + version
    with urllib.request.urlopen(
        f"https://api.github.com/repos/{REPO}/releases/tags/{tag}", timeout=30
    ) as response:
        release = json.load(response)
    if release["draft"] or release["prerelease"] or release["tag_name"] != tag:
        raise ValueError("Expected a published stable release")
    assets = {asset["name"]: asset for asset in release["assets"]}
    digests = {}
    for arch in ("x64", "arm64"):
        name = f"folderfox-{tag}-windows-{arch}-setup.exe"
        asset = assets[name]
        url = f"https://github.com/{REPO}/releases/download/{tag}/{name}"
        if asset["browser_download_url"] != url or asset["size"] <= 0:
            raise ValueError(f"Unexpected asset for {name}")
        with urllib.request.urlopen(url, timeout=120) as response:
            digest = hashlib.file_digest(response, "sha256").hexdigest()
        if asset["digest"] != "sha256:" + digest:
            raise ValueError(f"Digest mismatch for {name}")
        digests[arch] = digest

    edits = {}
    for suffix in ("", ".locale.en-US", ".installer"):
        path = HERE / f"KitsuneOrg.FolderFox{suffix}.yaml"
        text = path.read_text(encoding="utf-8")
        old = re.search(r"^PackageVersion: ([0-9.]+)$", text, re.M)[1]
        text = text.replace(old, version)
        if suffix == ".installer":
            for arch, digest in digests.items():
                pattern = rf"(windows-{arch}-setup\.exe\n +InstallerSha256: )[0-9a-fA-F]{{64}}"
                text, count = re.subn(pattern, rf"\g<1>{digest}", text)
                if count != 1:
                    raise ValueError(f"Unexpected installer manifest for {arch}")
        edits[path] = text
    for path, text in edits.items():
        path.write_text(text, encoding="utf-8")
    print(f"Verified both {tag} installers and updated {len(edits)} manifests")


if __name__ == "__main__":
    main()
