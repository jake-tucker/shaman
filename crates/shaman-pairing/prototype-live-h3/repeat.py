"""Collect complete anonymised traces from the compiled lab. Run after run.py."""
from pathlib import Path
import os, subprocess, sys
os.chdir(Path(__file__).resolve().parent)
out=Path('traces')
out.mkdir(exist_ok=True)
exe=Path("target/debug/prototype-live-h3"+(".exe" if os.name=="nt" else ""))
cases="baseline live cold loss retry recover expire pressure spare stall two strict proxy boundary revoke".split()
for i in range(1,11):
    with (out/f"run-{i:02}.txt").open("wb") as log:
        for case in cases:
            result=subprocess.run([exe,case],stdout=log,stderr=subprocess.PIPE)
            if result.returncode:
                print(i,case,result.stderr.decode())
                sys.exit(1)
    print("completed",i,flush=True)
