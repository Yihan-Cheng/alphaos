#!/usr/bin/env python3
"""Read completed S3-03 disk copies with debugfs and corroborate fresh-VM checks."""
from pathlib import Path
import argparse
import hashlib
import json
import subprocess
root=Path(__file__).resolve().parents[1]
parser=argparse.ArgumentParser(description=__doc__)
parser.add_argument('--run',type=Path,required=True)
args=parser.parse_args();out=args.run.resolve()
if not out.is_relative_to(root/'tests/results'):parser.error('Run must be under tests/results')
run=json.loads((out/'result.json').read_text());rows=[]
def sha(path):
 h=hashlib.sha256()
 with path.open('rb') as f:
  while b:=f.read(8*1024*1024):h.update(b)
 return h.hexdigest()
with (out/'offline-audit.log').open('w') as log:
 for sample in run['samples']:
  case=(root/sample['read_evidence']).parent.parent
  if not case.is_relative_to(out):raise RuntimeError('Case outside run')
  expected=bytearray((i*17+48)&255 for i in range(8197)) if sample['mode']=='buffered' else bytearray(b'A'*8197)
  if sample['mode']!='buffered':
   for offset in [0,4096,8196]:expected[offset]=0x70
  observed={}
  for role in ['root','data']:
   disk=case/(role+'.img');dump=case/('offline-'+role+'.bin')
   if sha(disk)!=sample['disk_hashes_after_read'][role]:raise RuntimeError('Disk changed after recorded guest read')
   cmd=['debugfs','-R',f'dump /home/s3-seed.bin {dump}',str(disk)]
   log.write('$ '+' '.join(cmd)+'\n');log.flush()
   p=subprocess.run(cmd,stdout=log,stderr=subprocess.STDOUT)
   if p.returncode!=0 or not dump.is_file():raise RuntimeError('Offline dump failed')
   data=dump.read_bytes();observed[role]={'size':len(data),'sha256':hashlib.sha256(data).hexdigest(),'matches_expected':data==expected,'still_original_seed':data==b'A'*8197}
   if sha(disk)!=sample['disk_hashes_after_read'][role]:raise RuntimeError('Read-only audit changed disk')
  reader=json.loads((root/sample['read_evidence']).read_text())
  persisted=any(v['matches_expected'] for v in observed.values())
  rows.append({'architecture':sample['architecture'],'mode':sample['mode'],'run':sample['run'],'disks':observed,'guest_reader_status':reader['status'],'reader_agrees_with_disk':persisted==(reader['status']=='PASS')})
result={'status':'PASS' if rows and all(r['reader_agrees_with_disk'] for r in rows) else 'FAIL','scope':'Read-only disk corroboration, not a kernel correctness PASS','samples':rows,'run_result_sha256':sha(out/'result.json'),'runner_sha256':sha(Path(__file__))}
(out/'offline-audit-result.json').write_text(json.dumps(result,indent=2)+'\n')
print(result['status']+': offline disk audit; '+str(out.relative_to(root)))
raise SystemExit(0 if result['status']=='PASS' else 1)
