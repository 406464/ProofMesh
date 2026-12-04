import http.client,sys,json
from pathlib import Path
arm,tool=sys.argv[1:3]
args=json.loads(sys.argv[3]) if len(sys.argv)>3 else {}
c=http.client.HTTPConnection('127.0.0.1',int(Path(__file__).with_name('port').read_text()),timeout=180)
c.request('POST','/'+arm,json.dumps({'action':tool,'args':args}))
print(c.getresponse().read().decode())
