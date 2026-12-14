"""Summarise the captured cold connections, excluding application probes."""
from pathlib import Path
import sys
import re
from collections import defaultdict
from statistics import median

data=Path(sys.argv[1] if len(sys.argv)>1 else "traces/lab.txt").read_text()
rows=defaultdict(list)
for engine,c,s,case,body in re.findall(r"BEGIN (\w+) (\d) (\d) (\S+)\n(.*?)END \4\n",data,re.S):
    if "accepted " not in body:
        continue
    before=body.split("handshake-end")[0]
    def total(prefix):
        return sum(int(n) for n in re.findall(r"^"+prefix+r" (\d+)",before,re.M))
    first=before.split("tls Client ")[1]
    server=total("tls Server")
    row=(total("tls Client"),server,total("udp C"),total("udp S"),total("pad Client"),
         total("client-ready"),total("accepted"),int("amplification-blocked" in before))
    group="matrix" if case in ("prepare","commit","connect","reconnect") else case
    rows[group,engine].append(row)
    if group=="matrix":
        rows["server",s].append(row)
        response=first[first.index("udp S "):].split("udp C ")[0]
        rows["first","flight"].append((sum(map(int,re.findall(r"udp S (\d+)",response))),))
        rows["later",s].append((first.count("udp S ")>6,))
print("case stack samples | client TLS | server TLS | client UDP | server UDP | client padding | ready us | accepted us | stalls")
for key,values in sorted(rows.items()):
    if key[0]=="later":
        print("Server",key[1],"more than six datagrams before the client proof",sum(v[0] for v in values),"of",len(values))
        continue
    print(*key,len(values),*(f"{min(v)}/{median(v):g}/{max(v)}" for v in zip(*values)),sep=" | ")
