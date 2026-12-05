#!/usr/bin/env python3
"""Turn a package-cli.sh bundle into native release downloads."""

import argparse
import hashlib
import json
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import tempfile


PROGRAMS = ('cayw', 'cayw-client', 'cayw-tui', 'cayw-webui')
RPM_SPEC = Path(__file__).resolve().parent.parent / 'packaging/linux/cayw.spec'


def run(*args, **kwargs):
    return subprocess.run(args, check=True, **kwargs)


def macos(bundle, downloads, version):
    name = f'cayw-{version}-macos-arm64'
    archive = downloads / f'{name}.tar.gz'
    dmg = downloads / f'{name}.dmg'
    with tarfile.open(archive, 'w:gz') as compressed:
        compressed.add(bundle, arcname=name)
    run('hdiutil', 'create', '-srcfolder', bundle, '-volname', f'CAYW {version}',
        '-format', 'UDZO', dmg)
    return archive, dmg


def linux(bundle, downloads, version, work):
    source = work / 'debian'
    payload = source / 'cayw'
    programs = payload / 'usr/bin'
    docs = payload / 'usr/share/doc/cayw'
    shutil.copytree(bundle / 'bin', programs)
    shutil.copytree(bundle / 'third-party', docs / 'third-party')
    for name in ('BUILD.json', 'LICENSE', 'THIRD-PARTY-NOTICES'):
        shutil.copy2(bundle / name, docs)

    # Use rpm's normal ELF dependency generator. Preserve the same binaries in
    # both package formats so acceptance can compare installed bytes with BUILD.
    topdir = work / 'rpm'
    run('rpmbuild', '-bb', '--target', 'x86_64',
        '--define', f'_topdir {topdir}', '--define', f'cayw_payload {payload}',
        '--define', f'cayw_version {version}', RPM_SPEC)
    rpm_name = f'cayw-{version}-1.x86_64.rpm'
    rpm = downloads / rpm_name
    shutil.copy2(topdir / 'RPMS/x86_64' / rpm_name, rpm)

    (source / 'control').write_text('Source: cayw\n\nPackage: cayw\nArchitecture: amd64\n', encoding='utf-8')
    dependencies = run('dpkg-shlibdeps', '-O', *(f'-e{programs / name}' for name in PROGRAMS),
                       cwd=work, text=True, stdout=subprocess.PIPE).stdout.strip()
    key, _, value = dependencies.partition('=')
    if key != 'shlibs:Depends' or not value:
        raise ValueError(f'dpkg-shlibdeps did not return shared library dependencies: {dependencies!r}')
    (docs / 'copyright').write_bytes((docs / 'LICENSE').read_bytes() + b'\n\n' +
                                     (docs / 'THIRD-PARTY-NOTICES').read_bytes())
    # Debian Installed-Size uses KiB rounded up per file, with 1 KiB per directory.
    installed_size = sum(1 if path.is_dir() else (path.stat().st_size + 1023) // 1024
                         for path in payload.rglob('*'))
    metadata = payload / 'DEBIAN'
    metadata.mkdir()
    (metadata / 'control').write_text(
        f'Package: cayw\nVersion: {version}-1\nArchitecture: amd64\n'
        'Maintainer: CAYW Contributors <noreply@github.com>\n'
        'Section: devel\nPriority: optional\n'
        'Homepage: https://github.com/changw98ic/CAYW\n'
        f'Installed-Size: {installed_size}\n'
        f'Depends: ca-certificates, {value}\n'
        'Description: CAYW native agent runtime with terminal and web clients\n',
        encoding='utf-8',
    )
    deb = downloads / f'cayw_{version}-1_amd64.deb'
    run('dpkg-deb', '--root-owner-group', '--build', payload, deb)
    return deb, rpm


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('bundle', type=Path)
    parser.add_argument('output', type=Path, help='new directory for archives and their SHA-256 files')
    args = parser.parse_args()
    bundle = args.bundle.resolve(strict=True)
    output = args.output.resolve()
    if output.exists():
        parser.error(f'output already exists: {output}')
    build = json.loads((bundle / 'BUILD.json').read_text(encoding='utf-8'))
    version = build['version']
    if not re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+', version):
        parser.error(f'native release packages require a Cargo version in X.Y.Z form: {version}')
    target = build['target']
    run('shasum', '-a', '256', '-c', 'SHA256SUMS', cwd=bundle)
    with tempfile.TemporaryDirectory(prefix='cayw-native-package-') as directory:
        work = Path(directory)
        downloads = work / 'downloads'
        downloads.mkdir()
        if target == 'aarch64-apple-darwin':
            assets = macos(bundle, downloads, version)
        elif target == 'x86_64-unknown-linux-gnu':
            assets = linux(bundle, downloads, version, work)
        else:
            parser.error(f'no release package format for Cargo target {target}')
        output.mkdir(parents=True, exist_ok=False)
        for asset in assets:
            checksum = hashlib.sha256(asset.read_bytes()).hexdigest()
            shutil.move(asset, output / asset.name)
            (output / f'{asset.name}.sha256').write_text(f'{checksum}  {asset.name}\n', encoding='ascii')
            print(f'{checksum}  {asset.name}')


if __name__ == '__main__':
    main()
