"""离线回归检查。示例：python3 docs/optimization/checks.py ./target/debug/wocli"""

import argparse
import csv
import json
import os
import subprocess
import tempfile
import time
import wave
from pathlib import Path

# 子进程只使用临时目录和虚构代理。不要回显原始诊断、路径或子进程日志。
USER, PASSWORD = "checkUser17", "dummySecret29"
PROXY = f"http://{USER}:{PASSWORD}@127.0.0.1:1"
LIST = "离线测试"


class Unavailable(Exception):
    pass


class App:
    def __init__(self, binary, root):
        self.binary, self.root = binary, root
        self.env = {
            k: os.environ[k]
            for k in ("PATH", "SYSTEMROOT", "WINDIR")
            if k in os.environ
        }
        self.env.update(
            HOME=str(root),
            USERPROFILE=str(root),
            TMPDIR=str(root),
            TEMP=str(root),
            TMP=str(root),
            WOCLI_HOME=str(root / "d"),
            WOCLI_RUNTIME_DIR=str(root / "r"),
            WOCLI_AUDIO_OUTPUT="null",
            APPDATA=str(root / "app"),
            LOCALAPPDATA=str(root / "local"),
            WOCLI_DOWNLOAD_DIR=str(root / "downloads"),
            HTTP_PROXY=PROXY,
            HTTPS_PROXY=PROXY,
            ALL_PROXY=PROXY,
        )

    def run(self, *args):
        return subprocess.run(
            [self.binary, *args],
            check=False,
            cwd=self.root,
            env=self.env,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            timeout=40,
        )

    def read(self, *args):
        result = self.run(*args, "--json")
        if result.returncode:
            raise Unavailable()
        return json.loads(result.stdout)

    def seed(self):
        # 两首音轨使用文件名以外的显示名，便于核对曲库元数据。
        with (self.root / "list.csv").open("w", encoding="utf-8", newline="") as f:
            rows = csv.writer(f)
            rows.writerow(("title", "artist", "duration", "path"))
            for i, seconds in enumerate((2, 15)):
                name = f"{i}.wav"
                with wave.open(str(self.root / name), "wb") as sound:
                    sound.setparams((1, 2, 8000, 0, "NONE", ""))
                    sound.writeframes(bytes(16000 * seconds))
                rows.writerow((f"曲目{i}", "演唱者", seconds, name))
        report = self.read(
            "playlist", "import", "list.csv", "--name", LIST, "--offline"
        )
        if report["summary"]["matched"] != 2:
            raise Unavailable()


def dry_run(app, action):
    app.seed()

    def snapshot():
        lists = app.read("playlist", "list")
        content = app.read("playlist", "inspect", LIST) if lists else None
        return lists, content, app.read("playlist", "backups", LIST)

    before = snapshot()
    extra = ("--entry", "1") if action == "drop" else ()
    # 明确拒绝不支持的选项或成功预览均可，关键是原数据和快照不变。
    result = app.run("playlist", action, LIST, *extra, "--dry-run")
    return result.returncode in (0, 1) and snapshot() == before


def doctor(app, *args):
    result = app.run("doctor", *args)
    if result.returncode or not result.stdout.strip():
        raise Unavailable()
    if args:
        json.loads(result.stdout)
    return all(
        secret.encode() not in result.stdout + result.stderr
        for secret in (USER, PASSWORD)
    )


def position(app, *args):
    result = app.run("lyrics-bar", *args, "--json")
    try:
        data = json.loads(result.stderr if result.returncode else result.stdout)
    except ValueError:
        return False
    if not isinstance(data, dict):
        return False
    if result.returncode:
        return data.get("ok") is False and bool(data.get("error"))
    return data.get("position", data.get("lyrics_bar_position")) == args[-1]


def retry(app, gapless):
    app.seed()
    app.read("config", "gapless", gapless)
    state = app.read("playlist", "play", LIST)
    if state["index"] != 0 or state["phase"] != "playing":
        raise Unavailable()
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        time.sleep(0.1)
        state = app.read("status")
        if state["index"] == 1 and state["phase"] == "playing":
            result = app.run("retry", "--json")
            if result.returncode:
                return False
            retried = json.loads(result.stdout)
            return (
                retried["phase"] == "playing"
                and retried["track"]["id"] == state["track"]["id"]
            )
    return False


def boss(app):
    app.seed()
    app.read("playlist", "play", LIST)
    app.read("next")
    state = app.read("boss", "on")
    if not state["boss"] or state["phase"] != "paused":
        return False
    app.run("prev", "--json")
    state = app.read("status")
    return state["boss"] and state["phase"] == "paused"


def local_search(app):
    app.seed()
    result = app.read("search", "--local", "演唱者", "--limit", "1", "--page", "2")
    return result["total"] == 2 and len(result["tracks"]) == 1


def metadata(app):
    app.seed()
    before = app.read("playlist", "show", LIST)[1]
    if (before["title"], before["artist"]) != ("曲目1", "演唱者"):
        raise Unavailable()
    app.read("play", str(app.root / "1.wav"))
    after = app.read("playlist", "show", LIST)[1]
    return all(before[k] == after[k] for k in ("id", "title", "artist"))


def home_mode(app):
    shared = app.root / "existing"
    shared.mkdir()
    shared.chmod(0o755)
    app.run("--home", str(shared), "config", "volume")
    return shared.stat().st_mode & 0o777 == 0o755


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path, help="本地构建的 wocli 可执行文件路径")
    binary = parser.parse_args().binary.resolve()
    if not binary.is_file() or not os.access(binary, os.X_OK):
        parser.error("需要指定可执行的本地文件")
    checks = [
        ("离线搜索歌手和分页", local_search),
        ("drop --dry-run 保留歌单和快照", dry_run, "drop"),
        ("delete --dry-run 保留歌单和快照", dry_run, "delete"),
        ("doctor 隐藏代理凭据", doctor),
        ("doctor --json 隐藏代理凭据", doctor, "--json"),
        ("歌词位置 left 返回 JSON 或结构化拒绝", position, "left"),
        (
            "歌词位置 position right 返回 JSON 或结构化拒绝",
            position,
            "position",
            "right",
        ),
        ("自然切歌后无参 retry 仍播放第二首（预加载关，对照）", retry, "false"),
        ("自然切歌后无参 retry 仍播放第二首（预加载开）", retry, "true"),
        ("老板模式下 prev 保持遮蔽和暂停", boss),
        ("绝对路径重播保留曲库标题及歌手", metadata),
    ]
    if os.name == "posix":
        checks.append(("查看音量不修改已有 --home 目录权限", home_mode))
    failed = uncovered = 0
    for label, test, *args in checks:
        try:
            with tempfile.TemporaryDirectory(
                prefix="wc-", dir="/tmp" if os.name == "posix" else None
            ) as tmp:
                app = App(binary, Path(tmp).resolve())
                try:
                    app.read("config", "tray", "false")
                    verdict = "PASS" if test(app, *args) else "FAIL"
                finally:
                    if app.run("daemon", "stop").returncode:
                        verdict = "FAIL（清理异常）"
        except (
            Unavailable,
            OSError,
            subprocess.TimeoutExpired,
            ValueError,
            KeyError,
            IndexError,
            TypeError,
        ) as exc:
            verdict = f"未覆盖（{type(exc).__name__}）"
        failed += verdict.startswith("FAIL")
        uncovered += verdict.startswith("未覆盖")
        print(verdict, label, flush=True)
    print(f"通过 {len(checks) - failed - uncovered}，失败 {failed}，未覆盖 {uncovered}")
    return int(failed + uncovered > 0)


if __name__ == "__main__":
    raise SystemExit(main())
