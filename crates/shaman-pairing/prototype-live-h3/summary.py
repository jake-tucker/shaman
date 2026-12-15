"""Read traces, check their invariants and report ranges across completed runs."""
from pathlib import Path
import os
import re
import statistics
from collections import defaultdict

os.chdir(Path(__file__).resolve().parent)
cases=defaultdict(list)
for trace in sorted(Path('traces').glob('run-*.txt')):
    blocks=re.findall(r'BEGIN (\w+)\n(.*?)END \1\n',trace.read_text(),re.S)
    assert len(set(k for k,_ in blocks))==len(blocks)==15,trace
    for k,b in blocks:
        cases[k].append(b)
        assert "joins=0/1" in b and "slots_free=64" in b
        assert "facts Client" in b and "facts Server" in b
        steps=re.findall(r'step ([^ ]+) conn=A stream=4 seq=(\d+) gap_us=(\d+)',b)
        assert len(steps)==b.count('step ') and steps
        assert all(int(x[1])<int(y[1]) for x,y in zip(steps,steps[1:]))
        if k in ('expire','boundary','pressure'):
            assert "snapshot conn=B" in b and "actions=1" in b and 'fence A' in b
        elif k=='revoke':
            assert 'no recovery' in b
        else:
            assert 'publisher exit RemoteTerminate { code: H3_REQUEST_CANCELLED }' in b
            code='0x0' if k=='baseline' else 'H3_REQUEST_CANCELLED'
            assert 'silent write after pending-read cancel Err(RemoteTerminate { code: '+code+' })' in b
        if k in ('recover','spare'):
            assert 'step recovered' in b and 'actions=1' in b and 'snapshot' not in b
        if k=='live':
            assert all('step '+s+' ' in b for s in ('standby','relay','punched','listener-off','return-LAN','login-lost'))
        if k=='pressure':
            assert 'MaxPathIdReached' in b
        if k!='two':
            assert not re.search(r'excess=[1-9]',b)
        if k in ('proxy','retry','loss','baseline','cold'):
            assert b.count("inner=1200")==3

def stats(items):
    return f'{min(items):.2f} / {statistics.median(items):.2f} / {max(items):.2f}'
def samples(bs,pat):
    return [int(x) for b in bs for x in re.findall(pat,b)]
print("case n | worst observed checkpoint gap per run in ms (min / median / max) | maximum queue sample")
for k,bs in cases.items():
    gaps=[max(samples([b],r'step .*?gap_us=(\d+)'))/1000 for b in bs]
    print(k,len(bs),stats(gaps),max(samples(bs,r'queue=(\d+)')))
for k,pat in [('expire','fresh_us'),('boundary','fresh_us'),('pressure','fresh_us'),('stall','health_us')]:
    print(k,pat.replace('_us','_ms'),stats([x/1000 for x in samples(cases[k],pat+r'=(\d+)')]))
for k in ['two','strict']:
    print(k,'maximum server sends per run with two Initials',
        [max(samples([b],r'received=2384 sent=(\d+)')) for b in cases[k]])
print("Retry unvalidated arrivals ignored",samples(cases['retry'],r'ignored=(\d+)'))
for k in ['live','cold','proxy','expire','pressure']:
    print(k,re.search(r'inner packets/bytes .*',cases[k][0]).group(0))
