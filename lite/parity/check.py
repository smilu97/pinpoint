"""Run after the selected Maven tests. Reuse their exact dependencies."""
from pathlib import Path
import base64
import json
import os
import subprocess
import tempfile
import xml.etree.ElementTree as ET

root = Path(__file__).resolve().parents[2]
os.chdir(root)
cp = [str(root / module / 'target/classes') for module in
      ['uristat/uristat-collector', 'inspector-module/inspector-web', 'metric-module/metric-commons']]
for module, test in [('web', 'AgentStatusTimelineBuilderTest'), ('alarm/alarm-common', 'WebhookAlarmSenderTest'),
                     ('commons-server', 'GrpcSpanBinderTest')]:
    report = next((root / module / 'target/surefire-reports').glob(f'TEST-*.{test}.xml'))
    value = ET.parse(report).find(".//property[@name='java.class.path']").get('value')
    cp.extend(value.split(os.pathsep))
with tempfile.TemporaryDirectory() as work:
    data = Path(work) / 'reference.json'
    subprocess.run([str(Path(os.environ['JAVA_17_HOME']) / 'bin/java'), '-cp', os.pathsep.join(dict.fromkeys(cp)), 'lite/parity/Reference.java', str(data)], check=True)
    reference = json.loads(data.read_text())
    for k in ['span', 'chunk']:
        reference[k] = base64.b64decode(reference[k]).hex()
    data.write_text(json.dumps(reference))
    result = subprocess.run(['cargo', 'test', '--manifest-path', 'lite/Cargo.toml', '--locked',
                    'compare_java_reference', '--', '--ignored', '--nocapture'],
                   env={**os.environ, 'PP_JAVA_REFERENCE': str(data)}, stdout=subprocess.PIPE, text=True)
    print(result.stdout)
    result.check_returncode()
    if 'test result: ok. 1 passed;' not in result.stdout:
        raise RuntimeError('Expected one Java comparison test')
