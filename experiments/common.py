"""Shared build, input generation and measurement I/O."""
import csv
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parents[1]
SAMPLES = ROOT / "samples"
VARIANTS = ("naive", "one-server", "waves")
RESERVE = 0.20
MODES = ("concurrent",)


def output(name):
    root = Path(os.getenv("OUT_ROOT", "results")).expanduser().resolve()
    out = root / time.strftime(f"{name}-%Y%m%d-%H%M%S")
    out.mkdir(parents=True)
    print("Results in", out, flush=True)
    return out


def save(path, data):
    temp = path.with_suffix(".tmp")
    temp.write_text(json.dumps(data, indent=2) + "\n")
    temp.replace(path)


def write_summary(out, rows, filename="summary.csv", *, network=None):
    if network is not None and rows and "wall_ms" in rows[0]:
        rows = [dict(r, estimated_latency_ms=network.read(r)) for r in rows]
    temp = out / (filename + ".tmp")
    with temp.open("x", newline="") as f:
        writer = csv.DictWriter(f, fieldnames=rows[0].keys())
        writer.writeheader()
        writer.writerows(rows)
    temp.replace(out / filename)


def ensure_trace():
    """Keep the cached path offline and install import tools only on a cache miss."""
    target = SAMPLES / "enwiki-parallel.tsv.gz"
    if target.is_file():
        return target

    generate("rebuild_enwiki_parallel.py")
    return target


def generate(script, *options):
    data = ROOT.parent / "updatable-okvs" / "data"
    if not (data / "enwiki_trace.py").is_file():
        raise SystemExit(f"Missing {data / 'enwiki_trace.py'}. Check out the matching updatable-okvs sibling.")

    def has_tokenizer(python):
        return subprocess.run([python, "-c", "import nltk, tqdm"], stderr=subprocess.DEVNULL).returncode == 0

    python = os.getenv("PYTHON") or sys.executable
    if not has_tokenizer(python):
        venv = ROOT / "traces" / ".enwiki-venv"
        interpreter = venv / "bin" / "python"
        if not interpreter.is_file():
            subprocess.run([python, "-m", "venv", venv], check=True)
        python = interpreter
        if not has_tokenizer(python):
            subprocess.run([python, "-m", "pip", "install", "-r", data / "requirements.txt"], check=True)
    subprocess.run([python, "-B", SAMPLES / script, *options], check=True)


def build(out, *, class_group=True):
    os.environ.setdefault("RUSTC_BOOTSTRAP", "1")
    os.environ.setdefault("RUSTFLAGS", "-C target-cpu=native")
    if platform.system() == "Darwin" and shutil.which("brew"):
        prefix = subprocess.check_output(["brew", "--prefix"], text=True).strip()
        ssl = subprocess.check_output(["brew", "--prefix", "openssl@3"], text=True).strip()
        for key, paths in [("CMAKE_PREFIX_PATH", [ssl, prefix]),
                           ("LIBRARY_PATH", [prefix + "/lib", ssl + "/lib"])]:
            os.environ[key] = os.pathsep.join(paths + ([os.environ[key]] if key in os.environ else []))
    with (out / "machine.txt").open("w") as f:
        print(platform.uname(), os.environ["RUSTFLAGS"], flush=True, file=f)
        print("Python", sys.version, file=f, flush=True)
        subprocess.run(["rustc", "--version"], stdout=f, check=True)
        if shutil.which("git"):
            for repo in (ROOT, ROOT.parent / "updatable-okvs"):
                if (repo / ".git").exists():
                    print(repo.name, file=f, flush=True)
                    subprocess.run(["git", "rev-parse", "HEAD"], cwd=repo, stdout=f, check=False)
        if shutil.which("lscpu"):
            subprocess.run(["lscpu"], stdout=f, check=False)
    cmd = ["cargo", "build", "--locked", "--release", "-p", "mkse2"]
    if class_group:
        cmd += ["--features", "class-group"]
    subprocess.run(cmd, check=True)
    return Path(os.getenv("CARGO_TARGET_DIR", "target")).resolve() / "release" / "mkse2"


def execute(cmd, out, stem):
    start = time.monotonic()
    with (out / f"{stem}.log").open("w") as log:
        print(json.dumps(cmd), file=log, flush=True)
        with subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True) as child:
            for line in child.stdout:
                print(line, end="", flush=True)
                print(line, end="", file=log, flush=True)
            if child.wait():
                raise subprocess.CalledProcessError(child.returncode, cmd)
    elapsed = time.monotonic() - start
    with (out / f"{stem}.csv").open() as f:
        rows = list(csv.DictReader(f))
    return elapsed, rows
