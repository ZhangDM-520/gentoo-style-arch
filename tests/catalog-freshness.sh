#!/usr/bin/env bash
set -euo pipefail
engine=$(realpath "${GSA_TEST_GSA_BIN:-$(command -v gsa)}")
python3 - "$engine" <<'PY'
import hashlib, json, os, subprocess, sys, tarfile, tempfile
from pathlib import Path

work = tempfile.TemporaryDirectory()
root = Path(work.name)
os.chdir(root)
os.environ.update(HOME=str(root), XDG_CACHE_HOME=str(root/'cache'),
                  PATH=str(root)+':'+os.environ['PATH'], GIT_CONFIG_COUNT='0',
                  GIT_CONFIG_NOSYSTEM='1')
for name in ('GSA_RECIPE_CATALOG_SHA256','GIT_DIR','GIT_WORK_TREE','GIT_INDEX_FILE'):
    os.environ.pop(name, None)
os.environ['GIT_CONFIG_GLOBAL'] = str(root / 'gitconfig')
os.environ['GSA_CONF'] = str(root / 'gsa.conf')
Path('gsa.conf').write_text('')
def git(*args):
    return subprocess.check_output(['git', *args], text=True).strip()

git('init', '-q', '-b', 'main')
git('config', 'user.name', 'Fixture')
git('config', 'user.email', 'fixture@example.invalid')
git('config', 'uploadpack.allowFilter', 'true')
git("config", "uploadpackfilter.tree.maxDepth", "0")
git('config', '--global', f'url.{root.as_uri()}.insteadOf',
    'https://github.com/ZhangDM-520/gsa-recipe.git')
pkg = Path('packages/demo')
pkg.mkdir(parents=True)
(pkg/'PKGBUILD').write_text('pkgname=demo\n')
(pkg/'gsa.toml').write_text('id="demo"\ngroups=["stable"]\nupdate_mode="stable"\n')
(pkg/'.SRCINFO').write_text('pkgbase = demo\npkgver = 1\npkgrel = 1\npkgname = demo\n')
def bundle():
    with tarfile.open('bundle','w:gz') as tar:
        for path in pkg.iterdir():
            tar.add(path, arcname=path.name)
    return hashlib.sha256(Path('bundle').read_bytes()).hexdigest()
Path('config').mkdir()
Path('config/build-defaults.conf').touch()
git('add','packages','config')
entry = dict(id='demo',path=str(pkg),groups=['stable'],update_mode='stable',stock={},
    srcinfo=dict(base=dict(pkgbase=['demo'],pkgver=['1'],pkgrel=['1']),outputs=dict(demo={})),
    source_tree=git('write-tree','--prefix=packages/demo/'),
    bundle=dict(url='https://example.invalid/demo.tar.gz',
                sha256=bundle()))
manifest = Path('manifest.json')
def publish():
    manifest.write_text(json.dumps(dict(format=1,recipes=[entry],shared={'config/build-defaults.conf':''})))
    git('add','manifest.json')
    git('commit','-qm','publication')
    return git('rev-parse','HEAD')

first = publish()
Path('curl').write_text("""#!/bin/sh
for url do :; done
if [ -n "$FAIL_CURL" ]; then
    echo "HTTP 404 $url" >&2
    exit "$FAIL_CURL"
fi
echo "$url" >> requests
case "$url" in
*.tar.gz) cat bundle ;;
*) cat manifest.json ;;
esac
""")
Path('curl').chmod(0o755)
url='https://raw.githubusercontent.com/ZhangDM-520/gsa-recipe/main/manifest.json'
def read(error=None):
    r=subprocess.run([sys.argv[1],'--read-recipe-catalog',url],capture_output=True,text=True)
    if error:
        assert r.returncode and error in r.stderr, (error,r)
    else:
        assert not r.returncode and r.stdout==manifest.read_text(),r
    return r
def download_failure_classes():
    probe='https://example.invalid/catalog?token=private-fixture'
    path=root/'cache/gsa/catalogs'/(hashlib.sha256(probe.encode()).hexdigest()+'.json')
    path.write_bytes(manifest.read_bytes())
    for code, cause in [('22','HTTP error'), ('28','timed out'), ('63','size limit'),
                        ('18','transport failure'), ('','cannot start curl')]:
        env=dict(os.environ,FAIL_CURL=code)
        if not code:
            env['PATH']=str(root/'empty')
        result=subprocess.run([sys.argv[1],'--read-recipe-catalog',probe],
                              env=env,capture_output=True,text=True)
        assert result.returncode and not result.stdout and cause in result.stderr,result
        assert 'private-fixture' not in result.stderr
        assert path.read_bytes()==manifest.read_bytes()
read()
download_failure_classes()
assert first in Path('requests').read_text(), 'manifest URL must pin the remote commit'
cache=root/'cache/gsa/catalogs'/(hashlib.sha256(url.encode()).hexdigest()+'.json')
before=Path('requests').read_bytes()
read()
assert Path('requests').read_bytes()==before, 'catalog_same_head_reuse: unchanged publication downloaded its manifest'
cache.write_bytes(b'tampered cache')
read()
assert Path('requests').read_bytes().count(first.encode())==2, 'catalog_same_head_reuse: did not replace wrong cache bytes'
Path("manifest.json").write_text("wrong")
def check_cached(flag):
    before=Path("requests").read_bytes()
    cached=subprocess.run([sys.argv[1],'--read-recipe-catalog',url,'--cached'],capture_output=True)
    assert cached.returncode==0 and cached.stdout==flag+cache.read_bytes(),cached
    assert Path("requests").read_bytes()==before
check_cached(b'\x01')
os.utime(cache,(1,1))
check_cached(b'\x00')
completion=subprocess.run([sys.argv[1],'--complete','-S','de'],capture_output=True,text=True)
assert completion.returncode==0 and 'demo' in completion.stdout and not completion.stderr,completion
result=subprocess.run([sys.argv[1],'-Qt'],capture_output=True,text=True)
assert result.returncode==0 and 'demo|' in result.stdout and 'stale recipe catalog' in result.stderr,result
cache.write_bytes(b'corrupt')
read("does not match Git commit")
Path("requests").write_text("")
for flags in (["-B","--dry-run","demo"],["-Qu"]):
    Path("requests").write_text("")
    result=subprocess.run([sys.argv[1],*flags],capture_output=True,text=True)
    assert first in Path("requests").read_text(),(flags,result)
    assert "does not match Git commit" in result.stderr,result
git("restore","manifest.json")
(pkg/'PKGBUILD').write_text('pkgname=demo # revised\n')
git('commit','-qam','forgot manifest')
read('demo: stale')
entry['source_tree']=git('rev-parse','HEAD:packages/demo')
second=publish()
read()
repository, = (root/'cache/gsa/catalogs').glob('*.git')
accepted=repository/'refs/gsa/accepted'
accepted.write_text('broken\n')
read('invalid accepted history')
accepted.write_text(second+'\n')
git('reset','--hard',first)
Path('git').write_text("""#!/bin/sh
case " $* " in *" merge-base "*) echo 'ancestry unavailable' >&2; exit 128;; esac
exec /usr/bin/git "$@"
""")
Path('git').chmod(0o755)
read('ancestry unavailable')
Path('git').unlink()
read('rollback')
git('reset','--hard',second)
read()
Path("config/build-defaults.conf").write_text("# stale policy\n")
git("commit","-qam","policy drift")
read("stale shared")
Path("config/build-defaults.conf").write_text("")
git("commit","-qam","restore policy")
digest=hashlib.sha256(manifest.read_bytes()).hexdigest()
os.environ['GSA_RECIPE_CATALOG_SHA256']=digest
Path('requests').unlink()
assert 'pinned' in read().stderr and not Path('requests').exists(), 'announce offline replay'
del os.environ['GSA_RECIPE_CATALOG_SHA256']
def stage(error=None):
    request=dict(bundles={'demo':entry},shared={},workers={},publication=dict(url=url,digest=digest))
    result=subprocess.run([sys.argv[1],'--stage-recipe-catalog'],input=json.dumps(request),capture_output=True,text=True)
    if error:
        assert result.returncode and error in result.stderr,result
    else:
        assert not result.returncode,result
    return result
stage('PKGBUILD differs')
entry['bundle']['sha256']=bundle()
publish()
digest=hashlib.sha256(read().stdout.encode()).hexdigest()
stage()
(pkg/"demo.install").write_text("changed")
git("add","packages")
entry["source_tree"]=git("write-tree","--prefix=packages/demo/")
publish()
digest=hashlib.sha256(read().stdout.encode()).hexdigest()
stage("demo.install")
entry['bundle']['sha256']=bundle()
publish()
digest=hashlib.sha256(read().stdout.encode()).hexdigest()
stage()
entry['groups']=['app']
stage('gsa.toml differs')
entry['groups']=['stable']
entry['srcinfo']['base']['pkgver']=['2']
stage('.SRCINFO differs')
entry['srcinfo']['base']['pkgver']=['1']
cached=root/'cache/gsa/recipes/bundles'/(entry['bundle']['sha256']+'.tar.gz')
cached.write_bytes(b'corrupt')
stage()
assert cached.read_bytes()==Path('bundle').read_bytes()
cached.write_bytes(b'corrupt')
Path('bundle').write_bytes(b'wrong')
Path('requests').write_text('')
message=stage('SHA-256 mismatch').stderr
assert 'corrupt cached bundle ignored' in message
assert entry['bundle']['sha256'] in message and hashlib.sha256(b'wrong').hexdigest() in message,message
assert len(Path('requests').read_text().splitlines())==1 and cached.read_bytes()==b'corrupt'
assert 'unchanged' in message,message
locked=entry['bundle']['sha256']
entry['bundle']['sha256']=hashlib.sha256(b'other').hexdigest()
publish()
entry['bundle']['sha256']=locked
assert 'publication changed' in stage('SHA-256 mismatch').stderr
PY
