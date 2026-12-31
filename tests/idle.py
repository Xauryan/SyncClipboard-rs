"""Idle Linux RSS and encrypted CLI smoke test. Never accesses the host clipboard."""
import os
from pathlib import Path
import secrets
import signal
import statistics
import subprocess
import tempfile
import time

BIN = Path("target/release").resolve()


def rss(process):
    assert process.poll() is None
    for line in Path(f"/proc/{process.pid}/status").read_text().splitlines():
        if line.startswith("VmRSS:"):
            return int(line.split()[1])
    raise RuntimeError("missing VmRSS")


def measure(root, encrypted):
    env = dict(os.environ, SC_HOME=str(root / "a"), SC_SERVER_DIR=str(root / "server"),
               SC_LISTEN="127.0.0.1:0", SC_PAIR_CODES="2")
    env.pop("SC_ENDPOINT", None)
    password = secrets.token_hex(32) + "\n"

    def cli(*args, secret=None, home="a"):
        return subprocess.check_output([BIN / "scd", *args], timeout=10, text=True, input=secret,
                                       env=dict(env, SC_HOME=str(root / home))).strip()

    def wait_status():
        for _ in range(100):
            if (root / "a").exists():
                try:
                    return cli("status")
                except subprocess.CalledProcessError:
                    pass
            time.sleep(0.05)
        raise RuntimeError("daemon did not start")

    server = subprocess.Popen([BIN / "sc-server", *(["--encrypted"] if encrypted else [])],
                              env=env, stdout=subprocess.PIPE, text=True)
    daemon = None
    try:
        uri = server.stdout.readline().strip()
        other = server.stdout.readline().strip()
        if encrypted:
            info = cli("vault", "create", uri, secret=password)
            admin = dict(word.split("=") for word in info.split())["signing"]
            assert cli("vault", "recovery", secret=password).startswith("scvault1")
            info = cli("vault", "join", other, admin, secret=password, home="b")
            device = dict(word.split("=") for word in info.split())["device"]
            cli("vault", "admit", device, secret=password)
            daemon = subprocess.Popen([BIN / "scd", "vault", "unlock", "--mock"], env=env,
                                      stdin=subprocess.PIPE, text=True)
            daemon.stdin.write(password)
            daemon.stdin.close()
        else:
            daemon = subprocess.Popen([BIN / "scd", "daemon", "--mock"], env=env)
        time.sleep(0.3)
        if not encrypted:
            assert wait_status() == "unpaired"
            cli("pair", uri)
        for _ in range(100):
            if wait_status().startswith("online "):
                break
            time.sleep(0.05)
        else:
            raise RuntimeError("client not online")
        time.sleep(3)
        samples = []
        for _ in range(20):
            samples.append((rss(daemon), rss(server)))
            time.sleep(0.25)
        print("encrypted" if encrypted else "plain", "KiB scd / server",
              [statistics.median(column) for column in zip(*samples)], samples)
        if encrypted:
            assert "epoch=2" in cli("vault", "revoke", device, secret=password)
            cli("push", "中文同步")
            for _ in range(100):
                if "event_seq=1 " in cli("status"):
                    break
                time.sleep(0.05)
            assert "event_seq=1 " in cli("status")
            assert cli("pull") == "中文同步"
            assert "中文同步" in cli("search", "中文")
        cli("stop")
        assert daemon.wait(5) == 0
    finally:
        if daemon and daemon.poll() is None:
            daemon.kill()
            daemon.wait()
        server.send_signal(signal.SIGINT)
        server.wait(5)


for mode in [False, True]:
    with tempfile.TemporaryDirectory() as tmp:
        measure(Path(tmp), mode)
