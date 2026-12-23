#!/bin/sh
set -eu

# Real-agent upstream tests, only in a disposable --network none OCI container.
ROOT="$(CDPATH='' cd "$(dirname "$0")/../../.." && pwd)"
if [ "$(uname -s)" != Linux ] || [ "$(id -u)" != 0 ] ||
   { [ ! -f /.dockerenv ] && [ ! -f /run/.containerenv ]; }; then
	printf '%s\n' 'BLOCKED: requires a disposable root Linux OCI container' >&2; exit 1
fi
for command in ip nft python3 mount conntrack; do
	command -v "$command" >/dev/null || { printf 'missing command: %s\n' "$command" >&2; exit 1; }
done
[ -x "${AGENT_BIN:?mount the real agent read-only}" ]
[ -x "${CORE_BIN:?mount the real Core binary read-only}" ]
[ -c /dev/net/tun ]
ip -j address show | python3 -c 'import json,sys; a=json.load(sys.stdin); assert [x["ifname"] for x in a if "UP" in x["flags"]] == ["lo"] and all(x["ifname"]=="lo" or not x.get("addr_info") for x in a), "refusing existing networking"'
if [ ! -e /usr/libexec/gofro/dns-flows ]; then
	mkdir -p /usr/libexec/gofro
	ln -s "$ROOT/deploy/openwrt/root/usr/libexec/gofro/dns-flows" /usr/libexec/gofro/dns-flows
fi
cmp "$ROOT/deploy/openwrt/root/usr/libexec/gofro/dns-flows" /usr/libexec/gofro/dns-flows
helpers=$ROOT/deploy/openwrt/root/usr/libexec/gofro
mkdir -p /etc/init.d /var/lock
ln -s "$helpers/service" /usr/libexec/gofro/service
if [ "$CORE_BIN" != /usr/bin/gofro-core ]; then ln -s "$CORE_BIN" /usr/bin/gofro-core; fi
# Replace procd only. Use the actual controller, Core, policy routes and TUN.
cat > /etc/init.d/gofro-core <<'EOF'
#!/bin/sh
set -eu
case "$1" in
	start)
		/usr/bin/gofro-core --openwrt --config /tmp/gofro-core/client.json \
			--status /tmp/gofro-core/status.json --queues 1 --lanes 2 \
			</dev/null >>/run/client.log 2>&1 &
		echo $! >/run/client.pid ;;
	stop)
		if [ -f /run/client.pid ]; then
			kill "$(cat /run/client.pid)" 2>/dev/null || true
			rm /run/client.pid
		fi ;;
	*) exit 2 ;;
esac
EOF
chmod 755 /etc/init.d/gofro-core

tag="gde$$" owned=''
r="${tag}r" c="${tag}c" w="${tag}w" v="${tag}v"
cleanup() {
	for ns in $owned; do
		for pid in $(ip netns pids "$ns"); do kill "$pid" 2>/dev/null || true; done
		ip netns del "$ns"
	done
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
for ns in "$r" "$c" "$w" "$v"; do
	ip netns add "$ns"
	owned="$owned $ns"
	ip -n "$ns" link set lo up
done
ip -n "$r" link add lan0 type veth peer name client0 netns "$c"
ip -n "$r" link add wan0 type veth peer name peer0 netns "$w"
ip -n "$r" link add outer type veth peer name vpn0 netns "$v"
for pair in "$r lan0" "$c client0" "$r wan0" "$w peer0" "$r outer" "$v vpn0"; do
	ns=${pair% *} device=${pair#* }
	ip -n "$ns" link set "$device" up
done
ip -n "$r" addr add 192.168.0.1/24 dev lan0
ip -n "$c" addr add 192.168.0.2/24 dev client0
ip -n "$r" -6 addr add 2001:db8:1::1/64 dev lan0 nodad
ip -n "$c" -6 addr add 2001:db8:1::2/64 dev client0 nodad
ip -n "$r" addr add 192.0.2.1/24 dev wan0
ip -n "$w" addr add 192.0.2.2/24 dev peer0
ip -n "$r" addr add 198.51.100.1/24 dev outer
ip -n "$v" addr add 198.51.100.2/24 dev vpn0
ip -n "$v" addr add 1.1.1.1/32 dev lo
ip -n "$v" addr add 1.0.0.1/32 dev lo
ip -n "$w" addr add 1.1.1.1/32 dev lo
ip -n "$w" addr add 1.0.0.1/32 dev lo
ip -n "$c" route add default via 192.168.0.1
ip -n "$w" route add default via 192.0.2.1
ip -n "$r" route add default via 192.0.2.2
# shellcheck disable=SC2016 # device is expanded only inside the owned namespace.
ip netns exec "$r" sh -eu -c '
 mount -t proc -o nosuid,nodev,noexec proc /proc
 printf "1\n" > /proc/sys/net/ipv4/ip_forward
 for device in all default lan0 wan0 outer; do printf "0\n" > "/proc/sys/net/ipv4/conf/$device/rp_filter"; done
'

python3 - "$r" "$c" "$w" "$v" "$AGENT_BIN" "$ROOT" <<'PY'
import base64
import hashlib
import json
import os
import pathlib
import select
import signal
import ssl
import subprocess
import sys
import tempfile
import time

r, c, w, v, binary, repo = sys.argv[1:]
helpers = pathlib.Path(repo)/'deploy/openwrt/root/usr/libexec/gofro'
def run(ns, *args, **kwargs):
    return subprocess.run(['ip', 'netns', 'exec', ns, *args], check=True, text=True, timeout=20, **kwargs)

server_code = r'''
import json,pathlib,socket,struct,sys,threading
address,log=sys.argv[1:]
lock=threading.Lock()
def name(data,off):
 out=[]
 while data[off]:
  n=data[off];off+=1;out.append(data[off:off+n].decode());off+=n
 return '.'.join(out),off+1
def answer(data,peer,transport):
 ident,flags,qd,an,ns,ar=struct.unpack_from('!6H',data)
 host,off=name(data,12);question_type=struct.unpack_from('!H',data,off)[0];end=off+4;cursor=end;options=[];do=False
 for _ in range(ar):
  _,cursor=name(data,cursor)
  kind,klass,ttl,length=struct.unpack_from('!HHIH',data,cursor);cursor+=10
  if kind==41:
   do=bool(ttl&0x8000);p=cursor
   while p<cursor+length:
    code,size=struct.unpack_from('!HH',data,p);options.append(code);p+=4+size
  cursor+=length
 event={'name':host,'peer':peer[0],'transport':transport,'options':options,'do':do,'qtype':question_type}
 with lock:
  with open(log,'a') as f:f.write(json.dumps(event)+'\n')
 question=data[12:end]
 if host.startswith('tc.') and transport=='udp':
  return struct.pack('!6H',ident,0x8380,1,0,0,0)+question
 if question_type==2 and not host:
  records=b'\xc0\x0c'+struct.pack('!HHIH',2,1,60,4)+b'\x02ns\x00'
 elif question_type==28:
  records=b'\xc0\x0c'+struct.pack('!HHIH',28,1,60,16)+socket.inet_pton(socket.AF_INET6,'2001:db8:2::80')
 else:
  records=b'\xc0\x0c'+struct.pack('!HHIH',1,1,60,4)+socket.inet_aton('203.0.113.80')
 count=1
 if host.startswith('large.'):
  for _ in range(24):
   payload=b'\xf0'+b'x'*240
   records+=b'\xc0\x0c'+struct.pack('!HHIH',16,1,60,len(payload))+payload;count+=1
 return struct.pack('!6H',ident,0x8180,1,count,0,0)+question+records
udp=socket.socket(socket.AF_INET,socket.SOCK_DGRAM);udp.bind((address,53))
tcp=socket.socket();tcp.setsockopt(socket.SOL_SOCKET,socket.SO_REUSEADDR,1);tcp.bind((address,53));tcp.listen(16)
def udp_loop():
 while True:
  data,peer=udp.recvfrom(65535);response=answer(data,peer,'udp')
  if address=='1.1.1.1' and name(data,12)[0]=='timeout.vpn.example':continue
  udp.sendto(response,peer)
def read(stream,size):
 data=b''
 while len(data)<size:
  part=stream.recv(size-len(data))
  if not part:raise EOFError()
  data+=part
 return data
def tcp_loop():
 while True:
  stream,peer=tcp.accept()
  with stream:
   stream.settimeout(5)
   data=read(stream,struct.unpack('!H',read(stream,2))[0]);response=answer(data,peer,'tcp')
   stream.sendall(struct.pack('!H',len(response))+response)
threading.Thread(target=udp_loop,daemon=True).start()
threading.Thread(target=tcp_loop,daemon=True).start()
print('ready',flush=True);threading.Event().wait()
'''

client_code = r'''
import json,socket,struct,sys
host,transport,ecs,server,qtype,port=sys.argv[1:]
family=socket.AF_INET6 if ':' in server else socket.AF_INET
qname=b''.join(bytes([len(s)])+s.encode() for s in host.split('.'))+b'\0'
question=qname+struct.pack('!HH',int(qtype),1)
options=struct.pack('!HH',65001,1)+b'x'
if ecs=='yes':options+=struct.pack('!HHHBB',8,7,1,24,0)+bytes([203,0,113])
packet=struct.pack('!6H',29001,0x100,1,0,0,1)+question+b'\0'+struct.pack('!HHIH',41,1232,0x8000,len(options))+options
with socket.socket(family,socket.SOCK_DGRAM if transport=='udp' else socket.SOCK_STREAM) as s:
 s.settimeout(7)
 if int(port):s.bind(('0.0.0.0',int(port)))
 s.connect((server,53))
 if transport=='udp':s.send(packet);data=s.recv(65535)
 else:
  s.sendall(struct.pack('!H',len(packet))+packet)
  with s.makefile('rb') as f:
   length=struct.unpack('!H',f.read(2))[0];data=f.read(length)
 ident,flags,qd,an,ns,ar=struct.unpack_from('!6H',data)
 assert ident==29001 and qd==1 and data[12:12+len(question)]==question
 print(json.dumps({'rcode':flags&15,'answer_count':an}))
'''

with tempfile.TemporaryDirectory(prefix='gofro-dns-egress-',dir='/run') as temporary:
    root=pathlib.Path(temporary)
    processes=[]
    def events(kind):
        path=root/(kind+'.jsonl')
        return [row for line in path.read_text().splitlines() if (row:=json.loads(line))['name']] if path.exists() else []
    def paths():
        return tuple(subprocess.run(['ip','netns','exec',r,'nft','get','element','inet','gofro_routing',name,'{ "lan0" }'],
                                   capture_output=True,timeout=3).returncode==0 for name in ('policy_live','warp_live'))
    def wait_paths(expected,limit=9):
        deadline=time.monotonic()+limit
        while time.monotonic()<deadline:
            assert agent.poll() is None
            if paths()==expected: return
            time.sleep(.15)
        raise AssertionError(('expected live paths',expected,paths()))
    def verified_status(expected):
        state=json.loads(run(r,'curl','-fsS','--max-time','3','http://127.0.0.1:8080/healthz',capture_output=True).stdout)
        assert state['vpn_enabled'] and state['core_active'] and state['tunnel_active'],state
        assert (state.get('handshake_age_seconds') is not None)==expected,state
    def query(host,transport='udp',expected=0,ecs='yes',server='192.168.0.1',qtype=1,port=0):
        result=json.loads(run(c,'python3','-c',client_code,host,transport,ecs,server,str(qtype),str(port),capture_output=True).stdout)
        assert result['rcode']==expected,(host,result)
        return result
    try:
        for kind,ns,address in [('direct',r,'127.0.0.1'),('native',r,'192.168.0.1'),('vpn',v,'1.1.1.1'),('warp',v,'1.0.0.1'),('wan',w,'1.1.1.1'),('wan-warp',w,'1.0.0.1')]:
            process=subprocess.Popen(['ip','netns','exec',ns,'python3','-u','-c',server_code,address,str(root/(kind+'.jsonl'))],stdout=subprocess.PIPE,text=True)
            processes.append(process)
            assert select.select([process.stdout],[],[],5)[0] and process.stdout.readline().strip()=='ready'
        keys=root/'keys'
        profiles=pathlib.Path(repo)/'deploy/core/profiles.py'
        for command in [('init','198.51.100.2','vpn.test'),('add','2','--warp')]:
            run(v,'python3',str(profiles),str(keys),*command)
        core=json.loads((keys/'client-2.json').read_text())
        assert core.pop('mode')=='client'
        der=ssl.PEM_cert_to_DER_cert(core['identity']['ca'])
        key='core:'+base64.b64encode(hashlib.sha256(der+b'vpn.test').digest()).decode()
        server=dict(name='DNS',emoji='',core=core,endpoint=core['endpoint'],public_key=key)
        vps=subprocess.Popen(['ip','netns','exec',v,'/usr/bin/gofro-core','--server','--config',str(keys/'server.json'),'--queues','1'])
        processes.append(vps)
        for _ in range(100):
            assert vps.poll() is None
            if subprocess.run(['ip','-n',v,'link','show','gt0'],capture_output=True).returncode==0:break
            time.sleep(.05)
        run(v,'ip','route','replace','10.202.1.0/24','dev','gt0')
        routing={'domain_rules':[{'name':target,'enabled':True,'matcher':{'type':'suffix','value':target+'.example'},'target':target} for target in ('direct','vpn','warp','block')],
                 'ip_rules':[],'default_target':'vpn','mode':'rules'}
        (root/'config.json').write_text(json.dumps({'vpn_enabled':True,'active_server_key':server['public_key'],'servers':[server], 'routing':routing}))
        (root/'empty.dat').write_bytes(b'')
        salt=bytes(range(32));digest=hashlib.scrypt(b'namespace-only',salt=salt,n=16384,r=8,p=1,dklen=32)
        (root/'password').touch(mode=0o600)
        (root/'password').write_text(f'gofro-scrypt-v1$16384$8$1${salt.hex()}${digest.hex()}')
        args=[binary,'--lan-interface','lan0','--lan-subnet','192.168.0.0/24','--listen','127.0.0.1:8080','--http-listen','192.168.0.1:8081','--https-listen','192.168.0.1:8443','--dns-listen','192.168.0.1:5353','--dns-upstream','127.0.0.1:53','--mode-command',str(helpers/'mode')]
        for flag,name in [('config','config.json'),('geosite','empty.dat'),('geoip','empty.dat'),('tls-cert','cert.pem'),('tls-key','key.pem'),('admin-password','password'),('setup-code','setup-code'),('management-dir','management'),('routing-state','routing.sqlite')]:args+=['--'+flag,str(root/name)]
        # A JSON import and a controller entry have different schemas.
        bad=json.loads((root/'config.json').read_text())
        bad['servers'][0]['core']['mode']='client'
        (root/'invalid.json').write_text(json.dumps(bad))
        validate=[binary,'--check-config','--geosite',str(root/'empty.dat'),'--geoip',str(root/'empty.dat'),'--config']
        run(r,*validate,str(root/'config.json'))
        rejected=subprocess.run(['ip','netns','exec',r,*validate,str(root/'invalid.json')],capture_output=True)
        assert rejected.returncode and b'unknown field `mode`' in rejected.stderr
        log=(root/'agent.log').open('w')
        agent=subprocess.Popen(['ip','netns','exec',r,*args],stdout=log,stderr=subprocess.STDOUT)
        processes.append(agent)
        for _ in range(150):
            assert agent.poll() is None,(root/'agent.log').read_text()
            if 'Gofro agent started' in (root/'agent.log').read_text():break
            time.sleep(.1)
        else:raise AssertionError('real agent did not become ready')
        wait_paths((True,True))
        verified_status(True)
        watch=subprocess.Popen(['ip','netns','exec',r,str(helpers/'direct'),'watch','lan0'])
        processes.append(watch)
        for target,source,kind in [('direct','127.0.0.1','direct'),('vpn','10.202.0.2','vpn'),('warp','10.202.1.2','warp')]:
            for transport in ('udp','tcp'):
                host=transport+'.'+target+'.example'
                query(host,transport)
                received=[row for row in events(kind) if row['name']==host]
                assert received and all(row['peer']==source and row['do'] and 65001 in row['options'] for row in received),received
                assert all((8 in row['options'])==(target=='direct') for row in received),received
            print('PASS: actual',target,'DNS source, UDP/TCP ingress, EDNS and no shared resolver cache',flush=True)
        query('unmatched.example')
        assert any(row['name']=='unmatched.example' and row['peer']=='10.202.0.2' for row in events('vpn'))
        for target,source in [('vpn','10.202.0.2'),('warp','10.202.1.2')]:
            for transport in ('udp','tcp'):
                host=transport+'6.'+target+'.example'
                assert query(host,transport,server='2001:db8:1::1',qtype=28)['answer_count']==0
                received=[row for row in events(target) if row['name']==host]
                assert received and all(row['peer']==source and row['qtype']==28 and 8 not in row['options'] for row in received),received
        print('PASS: IPv6 client DNS and AAAA questions use protected IPv4 upstreams without an IPv6 escape',flush=True)
        query('printer.home.arpa')
        assert any(row['name']=='printer.home.arpa' for row in events('direct'))
        for target,source in [('vpn','10.202.0.2'),('warp','10.202.1.2')]:
            for prefix in ('tc','large'):
                host=prefix+'.'+target+'.example'
                query(host)
                received=[row for row in events(target) if row['name']==host]
                assert {row['transport'] for row in received}=={'udp','tcp'},received
                assert all(row['peer']==source and 8 not in row['options'] for row in received),received
        print('PASS: truncated and full-buffer UDP fall back to TCP on the same VPN/WARP path',flush=True)
        # Independent of the two resolver IPs, stale reserved-mark NAT tuples
        # must fail closed if another local socket reuses a DNS five-tuple.
        stale = r'''
import socket,struct,subprocess
qname=b'\x05stale\x07example\0'
packet=struct.pack('!6H',29002,0x100,1,0,0,0)+qname+struct.pack('!HH',1,1)
for port,first,second in ((42053,0x20000,0x60000),(42054,0x60000,0x20000)):
 with socket.socket(socket.AF_INET,socket.SOCK_DGRAM) as s:
  s.settimeout(1);s.setsockopt(socket.SOL_SOCKET,socket.SO_MARK,first)
  s.bind(('10.202.0.2',port));s.connect(('1.0.0.1',53));s.send(packet)
  assert s.recv(4096)[:2]==packet[:2]
  s.setsockopt(socket.SOL_SOCKET,socket.SO_MARK,second)
  try:s.send(packet);s.recv(4096)
  except (TimeoutError,PermissionError):pass
  else:raise AssertionError('stale DNS NAT binding escaped through the wrong path')
  subprocess.run(['conntrack','-D','-f','ipv4','-p','udp','-s','10.202.0.2','-d','1.0.0.1','--sport',str(port),'--dport','53'],check=True,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
  s.send(packet);assert s.recv(4096)[:2]==packet[:2]
'''
        run(r,'python3','-c',stale)
        print('PASS: reused local DNS sockets cannot retain non-WARP/WARP NAT bindings across mark changes',flush=True)
        before=len(events('direct'))+len(events('vpn'))+len(events('warp'))
        query('blocked.block.example',expected=5)
        assert len(events('direct'))+len(events('vpn'))+len(events('warp'))==before
        query('timeout.vpn.example')
        for kind in ('vpn','direct'):
            assert any(row['name']=='timeout.vpn.example' for row in events(kind))
        assert paths()==(True,True)
        print('PASS: individual upstream timeout retries via local DNS while probes stay healthy',flush=True)
        # Lose one reachability probe without interrupting working sessions.
        run(v,'nft','-f','-',input='add table inet fault\nadd chain inet fault dns { type filter hook input priority 0; }\nadd rule inet fault dns ip daddr 1.1.1.1 udp dport 53 numgen inc mod 100 == 0 counter drop\n')
        for _ in range(32):
            assert paths()==(True,True)
            time.sleep(.1)
        assert 'counter packets 1 ' in run(v,'nft','list','table','inet','fault',capture_output=True).stdout
        run(v,'nft','flush','chain','inet','fault','dns')
        run(v,'nft','add','rule','inet','fault','dns','ip','daddr','1.0.0.1','udp','dport','53','drop')
        wait_paths((True,False))
        query('offline.warp.example')
        assert any(row['name']=='offline.warp.example' for row in events('direct'))
        query('still-working.vpn.example')
        assert any(row['name']=='still-working.vpn.example' for row in events('vpn'))
        run(v,'nft','delete','table','inet','fault')
        wait_paths((True,True))
        print('PASS: lost probe retried; WARP-only failure uses Direct while VPN stays online',flush=True)
        run(r,'ip','rule','del','pref','81')
        wait_paths((False,False))
        wait_paths((True,True))
        assert events('wan')==[] and events('wan-warp')==[],'protected DNS escaped over WAN without the policy rule'
        run(r,'ip','route','del','default','dev','gt0','table','100','metric','10')
        wait_paths((False,False))
        wait_paths((True,True))
        run(r,'ip','link','set','gt0','down')
        wait_paths((False,False))
        wait_paths((True,True))
        print('PASS: production monitor repairs a missing rule, route and down TUN',flush=True)
        vps.send_signal(signal.SIGSTOP)
        wait_paths((False,False))
        verified_status(False)
        for target in ('vpn','warp','block'):
            query('no-tunnel.'+target+'.example')
            assert any(row['name']=='no-tunnel.'+target+'.example' for row in events('native'))
        vps.send_signal(signal.SIGCONT)
        wait_paths((True,True),20)
        verified_status(True)
        os.kill(int(pathlib.Path('/run/client.pid').read_text()),signal.SIGKILL)
        wait_paths((False,False))
        wait_paths((True,True),25)
        query('before.vpn.example',port=49200)
        assert any(row['name']=='before.vpn.example' for row in events('vpn'))
        agent.send_signal(signal.SIGSTOP)
        wait_paths((False,False))
        # The independent procd helper must retire the old DNS redirect.
        for _ in range(40):
            assert watch.poll() is None
            if not run(r,'conntrack','-L','-p','udp','--sport','49200','--dport','53',capture_output=True).stdout:break
            time.sleep(.1)
        else: raise AssertionError('stale DNS redirect survived expiry')
        query('expired.vpn.example',port=49200)
        assert any(row['name']=='expired.vpn.example' for row in events('native'))
        agent.send_signal(signal.SIGCONT)
        wait_paths((True,True))
        for _ in range(40):
            if not run(r,'conntrack','-L','-p','udp','--sport','49200','--dport','53',capture_output=True).stdout:break
            time.sleep(.1)
        else: raise AssertionError('native DNS flow survived resumption')
        query('resumed.vpn.example',port=49200)
        assert any(row['name']=='resumed.vpn.example' for row in events('vpn'))
        assert events('wan')==[] and events('wan-warp')==[]
        print('PASS: suspended VPS, killed Core and suspended agent all recover through native DNS',flush=True)
        run(r,'nft','delete','table','inet','gofro_routing')
        wait_paths((True,True),15)
        query('repaired.warp.example')
        assert any(row['name']=='repaired.warp.example' for row in events('warp'))
        print('PASS: deleted routing table rebuilt from saved policy',flush=True)
        agent.terminate();agent.wait(timeout=5);log.close()
        saved=json.loads((root/'config.json').read_text());saved['vpn_enabled']=False
        (root/'config.json').write_text(json.dumps(saved))
        log=(root/'agent-off.log').open('w')
        agent=subprocess.Popen(['ip','netns','exec',r,*args],stdout=log,stderr=subprocess.STDOUT)
        processes.append(agent)
        for _ in range(150):
            assert agent.poll() is None,(root/'agent-off.log').read_text()
            if 'Gofro agent started' in (root/'agent-off.log').read_text():break
            time.sleep(.1)
        else:raise AssertionError('VPN-off agent did not become ready')
        wait_paths((True,False))
        before=len(events('vpn'))+len(events('warp'))
        query('disabled.warp.example')
        query('disabled.vpn.example')
        query('disabled.block.example',expected=5)
        assert any(row['name']=='disabled.vpn.example' for row in events('direct'))
        assert any(row['name']=='disabled.warp.example' for row in events('direct'))
        assert len(events('vpn'))+len(events('warp'))==before
        print('PASS: intentional VPN-off uses Direct for VPN and WARP DNS',flush=True)
    finally:
        for process in reversed(processes):
            if process.poll() is None:
                process.terminate()
                try:process.wait(timeout=5)
                except subprocess.TimeoutExpired:process.kill();process.wait(timeout=5)
        if 'log' in locals():
            log.close()
            if sys.exc_info()[0] is not None:
                for path in (root/'agent.log',root/'agent-off.log',pathlib.Path('/run/client.log')):
                    if path.exists():print(path.read_text()[-3000:],file=sys.stderr)
PY
