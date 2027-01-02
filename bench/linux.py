#!/usr/bin/env python3
# SPDX-License-Identifier: BUSL-1.1
"""Changes the disks of virtual machines, as their own kernels have them, and stops some dead in the middle of a change.

    bench/linux.py [--keep <folder>] [<machine>...]

Each machine has other disks, and boots Ubuntu's kernel. One that is cut off is started again on the same disks, and what was cut off is
finished or reversed. As many run side by side as there are processors, without KVM where there is none. Needs, on Ubuntu 24.04:
qemu-system-x86, busybox-static, cpio, zstd, exfatprogs, linux-image-generic with its modules, and the tools that the tests need. Reading the kernel needs root.
"""
import argparse
import concurrent.futures
import glob
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(HERE)
SECONDS = 400
TOOLS = ('partx blockdev mke2fs resize2fs e2fsck dumpe2fs mkntfs ntfsresize ntfsinfo ntfscat ntfsrecover ntfs-3g.probe '
         'ntfscp mkfs.fat mkfs.exfat sgdisk mkswap losetup').split()
# The kernel has these beside it. One that loads is one that it finds the others for.
MODULES = 'nls_iso8859-1 ntfs3 exfat'.split()
DONE = 'over Done { windows_checks: false, restart: false }'


class Kind:
    """A machine: the size of its disk's sectors, and what is done to it."""

    def __init__(self, does, sector=512, **how):
        self.does, self.sector, self.how = does, sector, how


MACHINES = {
    'twins': Kind('listing'),
    'a disk that is pulled out': Kind('pulled'),
    'files after a power cut, sectors of 512 bytes': Kind('files'),
    'files after a power cut, sectors of 4,096 bytes': Kind('files', 4096),
    'sectors of 512 bytes': Kind('changes'),
    'sectors of 4,096 bytes': Kind('changes', 4096),
    # Each stops once the journal has so many records, and so much later. The second record of a resize is that it is ready for its
    # last step, and those of a disk image come two for each 16 MiB.
    **{f'{what}, stopped {later} ms after record {record}, {way}': Kind('cut_off', sector, what=what, record=record, later=later, way=way)
       for what, record, later, way, sector in (
           ('ext4', 1, 300, 'reversed', 512), ('ext4', 2, 0, 'finished', 512), ('ext4', 2, 5, 'reversed', 4096),
           ('ext4', 2, 20, 'finished', 4096),
           ('ntfs', 1, 500, 'reversed', 512), ('ntfs', 2, 0, 'reversed', 512), ('ntfs', 2, 5, 'finished', 4096),
           ('image', 1, 5, 'finished', 512), ('image', 4, 10, 'finished', 512), ('image', 7, 50, 'finished', 4096))},
}

INIT = r'''#!/bin/busybox sh
/bin/busybox --install -s /bin; export PATH=/tools:/bin
mount -t proc p /proc; mount -t sysfs s /sys; mount -t devtmpfs d /dev; mount -t tmpfs t /tmp
exec >/dev/ttyS0 2>&1 </dev/ttyS0; stty raw -echo
dmesg -n 1
for disk in /sys/block/*; do
  [ "$(cat $disk/serial 2>/dev/null)" = JOURNAL ] && mount -t ext4 /dev/${disk##*/} /journal
done
for module in /modules/*.ko; do insmod $module; done
echo READY
while read -r line; do (eval "$line"); echo "DONE $?"; done
poweroff -f
'''


def image(folder):
    """Builds the machines' initramfs, with the bench program and the filesystems' tools."""
    subprocess.run(['cargo', 'build', '--example', 'bench'], cwd=REPO, check=True)
    kernel = sorted(glob.glob('/boot/vmlinuz-*-generic'), key=os.path.getmtime)[-1]
    root = f'{folder}/root'
    for name in ['bin', 'tools', 'proc', 'sys', 'dev', 'tmp', 'journal', 'mnt', 'etc', 'modules']:
        os.makedirs(f'{root}/{name}')
    shutil.copy('/bin/busybox', f'{root}/bin/busybox')
    path = f'{os.environ["PATH"]}:/usr/sbin:/sbin'
    programs = {tool: shutil.which(tool, path=path) for tool in TOOLS}
    missing = [tool for tool, program in programs.items() if not program]
    if missing:
        sys.exit(f'not installed: {", ".join(missing)}')
    programs['bench'] = f'{os.environ.get("CARGO_TARGET_DIR", f"{REPO}/target")}/debug/examples/bench'
    for name, program in programs.items():
        shutil.copy(program, f'{root}/tools/{name}')
        subprocess.run(['strip', f'{root}/tools/{name}'], check=True)
        # Each brings the libraries that it is linked to.
        for library in re.findall(r'(/\S+\.so\S*)', subprocess.run(['ldd', program], capture_output=True, text=True).stdout):
            os.makedirs(root + os.path.dirname(library), exist_ok=True)
            shutil.copy(library, root + library)
    release = os.path.basename(kernel).removeprefix('vmlinuz-')
    for module in MODULES:
        found = glob.glob(f'/lib/modules/{release}/kernel/fs/**/{module}.ko.zst', recursive=True)
        if not found:
            sys.exit(f'not installed: {module}, a module of {release}')
        subprocess.run(['zstd', '-q', '-d', found[0], '-o', f'{root}/modules/{module}.ko'], check=True)
    with open(f'{root}/init', 'w') as init:
        init.write(INIT)
    os.chmod(f'{root}/init', 0o755)
    initrd = f'{folder}/initrd.img'
    subprocess.run(f'cd {root} && find . | cpio -o -H newc --quiet | gzip -1 >{initrd}', shell=True, check=True)
    return kernel, initrd


class Machine:
    def __init__(self, name, folder, kernel, initrd):
        self.name, self.failed, self.how = name, [], ''
        self.kind, self.kernel, self.initrd = MACHINES[name], kernel, initrd
        self.folder = f'{folder}/{re.sub("[^a-z0-9]+", "-", name)}'
        os.makedirs(self.folder)
        self.said = open(f'{self.folder}/said.log', 'w')
        self.machine = self.over = None
        self.journal = self.blank('journal', 128)
        subprocess.run(['mke2fs', '-q', '-F', '-t', 'ext4', self.journal], check=True)

    def blank(self, name, mib):
        path = f'{self.folder}/{name}.disk'
        with open(path, 'wb') as file:
            file.truncate(mib << 20)
        return path

    def start(self, *disks):
        """Starts it with these, each a file, a model and a serial."""
        accelerated = ['-accel', 'kvm', '-cpu', 'host'] if os.access('/dev/kvm', os.W_OK) else ['-accel', 'tcg']
        command = [
            'qemu-system-x86_64', '-machine', 'q35', '-m', '1024', *accelerated, '-display', 'none', '-nodefaults',
            '-serial', 'stdio', '-monitor', f'unix:{self.folder}/monitor,server,nowait', '-no-reboot',
            '-kernel', self.kernel, '-initrd', self.initrd, '-append', 'console=ttyS0 quiet panic=-1',
            '-drive', f'file={self.journal},format=raw,if=none,id=journal',
            '-device', 'virtio-blk-pci,drive=journal,serial=JOURNAL', '-device', 'virtio-scsi-pci',
        ]
        for n, (file, model, serial) in enumerate(disks):
            size = self.kind.sector
            command += ['-drive', f'file={file},format=raw,if=none,id=d{n}', '-device',
                        f'scsi-hd,drive=d{n},id=s{n},product={model},serial={serial},'
                        f'logical_block_size={size},physical_block_size={size}']
        self.machine = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.over = threading.Timer(SECONDS, self.machine.kill)
        self.over.start()
        self.until('READY')

    def cut(self):
        """The power fails."""
        self.machine.kill()
        self.machine.wait()
        self.over.cancel()

    def until(self, wanted):
        """What the machine says until a line that starts with `wanted`, that line included."""
        heard = []
        for line in self.machine.stdout:
            line = line.decode(errors='replace').strip()
            self.said.write(line[:300] + '\n')
            self.said.flush()
            heard.append(line)
            if line.startswith(wanted):
                return heard
        raise RuntimeError(f'it never said {wanted}')

    def say(self, line):
        self.said.write(f'> {line}\n')
        self.machine.stdin.write(f'{line}\n'.encode())
        self.machine.stdin.flush()

    def ask(self, line, *wanted):
        """Has a command run, which is to go well and to say each of `wanted`."""
        self.say(line)
        heard = self.until('DONE')
        said = '\n'.join(heard)
        self.check(heard[-1] == 'DONE 0', f'{line}: {heard[-1]}')
        for what in wanted:
            self.check(what in said, f'{line}: it never said {what!r}')
        return said

    def bench(self, command, *wanted):
        return self.ask(f'bench /journal/j {command}', *wanted)

    def check(self, holds, what):
        if not holds:
            self.failed.append(what)

    def device(self, listed, serial):
        return re.search(rf'^(\w+) model=.* serial="{serial}"', listed, re.M)[1]

    def listing(self):
        """Two disks of one model, of which one is in use."""
        self.start((self.blank('a', 100), 'TWIN', 'A1'), (self.blank('b', 100), 'TWIN', 'B2'))
        listed = self.bench('list', 'model="TWIN" serial="A1"', 'model="TWIN" serial="B2"', 'Whole(Empty)', 'mounted at /journal')
        self.bench('make A1 1 50 ext4', DONE)
        self.bench('make A1 60 20 none', DONE)
        name = self.device(listed, 'A1')
        self.ask(f'mount /dev/{name}1 /mnt; mkswap /dev/{name}2; swapon /dev/{name}2')
        self.bench('list', 'part 1 1+50', 'free 51+9', 'it is mounted at /mnt', 'it is used as swap')
        self.ask(f'exec 5</dev/{self.device(listed, "B2")}; bench /journal/j list', 'has it open')
        self.bench('format A1 disk none', 'NotDone(InUse(')
        self.bench('format B2 disk none', DONE)

    def pulled(self):
        """One that is pulled out as it is written to."""
        self.start((self.blank('a', 300), 'ONE', 'A1'))
        self.ask('dd if=/dev/urandom of=/tmp/image bs=1M count=100 2>/dev/null')
        self.say('bench /journal/j image A1 disk /tmp/image')
        self.until('far 32')
        with socket.socket(socket.AF_UNIX) as monitor:
            monitor.connect(f'{self.folder}/monitor')
            monitor.sendall(b'device_del s0\n')
            time.sleep(1)
        heard = '\n'.join(self.until('DONE'))
        self.check('CutOff' in heard or DONE in heard, 'it did not say that it was cut off')
        self.how = 'pulled out in time' if 'CutOff' in heard else 'too late'

    def changes(self):
        """Every kind of change, on parts that the kernel then mounts."""
        self.start((self.blank('a', 200), 'ONE', 'A1'))
        name = self.device(self.bench('list', f'sector={self.kind.sector}'), 'A1')
        for made in ('1 80 ext4', '81 40 ntfs', '121 20 fat', '150 10 none'):
            self.bench(f'make A1 {made}', DONE)
        self.ask(f'sgdisk -v /dev/{name}', 'No problems found')
        self.ask(f'mount /dev/{name}1 /mnt && seq 900000 > /mnt/a && sync && md5sum /mnt/a > /tmp/sum')
        self.bench('delete A1 1', 'NotDone(InUse(Mounted("/mnt")))')
        # Another part can be changed meanwhile, and the kernel is told of it.
        self.bench('delete A1 4', DONE)
        self.ask('umount /mnt')
        self.bench('resize A1 1 40', DONE)
        self.ask(f'mount /dev/{name}1 /mnt && md5sum -c /tmp/sum && umount /mnt')
        self.bench('resize A1 2 30', 'over Done { windows_checks: true, restart: false }')
        self.bench('resize A1 2 35', 'NotDone(Unchecked)')
        self.ask(f'fsck.fat -n /dev/{name}3 2>/dev/null; dd if=/dev/{name}3 bs=512 count=1 2>/dev/null | grep -c FAT', '1')
        self.bench('format A1 1 ntfs', DONE)
        self.ask(f'ntfsresize -i /dev/{name}1 > /dev/null')
        self.bench('format A1 disk none', DONE)
        self.bench('list', 'free 1+198')
        self.ask(f'sgdisk -v /dev/{name}; ls /dev/{name}*', 'No problems found')

    def files(self):
        """Opens the files of parts whose computer lost its power, and leaves the disk as it was."""
        disk = (self.blank('a', 300), 'ONE', 'A1')
        self.start(disk)
        kinds = {1: 'ext4', 2: 'ntfs3 -o iocharset=utf8', 3: 'vfat -o utf8=1', 4: 'exfat -o iocharset=utf8'}
        for made in ('1 60 ext4', '61 60 ntfs', '121 60 fat', '181 60 none'):
            self.bench(f'make A1 {made}', DONE)
        self.ask('mkfs.exfat -q /dev/sda4 > /dev/null')
        for number, kind in kinds.items():
            self.ask(f'mkdir /mnt/{number}; mount -t {kind} /dev/sda{number} /mnt/{number}')
            self.ask(f'cd /mnt/{number}; echo early > early; sync; for i in $(seq 40); do echo "late $i" > "späť $i"; done; sync')
        self.cut()

        self.start(disk)
        sum_ = self.ask('sync; md5sum < /dev/sda').splitlines()[0]
        for number, kind in kinds.items():
            self.ask(f"bench /journal/j look A1 {number} 'set -- späť*; echo $# of them; cat early \"späť 40\"; ! touch new 2>/dev/null'", '40 of them', 'early', 'late 40')
        self.ask(f"bench /journal/j look A1 1 'bench /journal/j list; bench /journal/j delete A1 1'", 'bench has it open', 'NotDone(InUse(')
        self.ask('echo 3 > /proc/sys/vm/drop_caches; md5sum < /dev/sda', sum_)
        # Nothing of it is left: the disk can be changed.
        self.bench('format A1 disk none', DONE)

    def cut_off(self, what, record, later, way):
        """Stops dead in the middle of a change, starts again, and goes on with it."""
        disk = (self.blank('a', 300), 'ONE', 'A1')
        self.start(disk)
        if what == 'image':
            self.ask('head -c 60000000 /dev/urandom > /journal/image && sync')
            change, further = 'image A1 disk /journal/image', 'finish /journal/image'
        else:
            self.bench(f'make A1 1 250 {what}', DONE)
            self.ask('seq 3000000 > /tmp/a; md5sum < /tmp/a > /journal/sum; sync')
            fills = 'mount /dev/sda1 /mnt; cp /tmp/a /mnt/a$i; umount /mnt' if what == 'ext4' else 'ntfscp -f -q /dev/sda1 /tmp/a a$i'
            self.ask(f'for i in 1 2 3; do {fills}; done')
            change, further = 'resize A1 1 150', 'finish -' if way == 'finished' else 'reverse'
        self.say(f'bench /journal/j {change}')
        self.until(f'record {record}')
        time.sleep(later / 1000)
        self.cut()

        self.start(disk)
        left = self.bench('left')
        over = self.bench(further) if 'CutOff' in left or 'Over' in left else ''
        self.check('CutOff' not in over, f'it was not over: {over}')
        self.how = ('it was cut off' if 'CutOff' in left else 'before anything counted' if 'Over' in left else 'not begun, or over')
        self.bench('left', 'DONE 0')
        if what == 'image':
            if DONE in over:
                self.ask('cmp -n 60000000 /journal/image /dev/sda')
            return
        self.ask('sgdisk -v /dev/sda', 'No problems found')
        self.ask('e2fsck -fn /dev/sda1 > /dev/null' if what == 'ext4' else 'ntfsresize -f -i /dev/sda1 > /dev/null')
        read = 'cat /mnt/a$i' if what == 'ext4' else 'ntfscat -f /dev/sda1 a$i'
        mount = 'mount -o ro /dev/sda1 /mnt; ' if what == 'ext4' else ''
        self.ask(f'{mount}for i in 1 2 3; do {read} | md5sum | cmp - /journal/sum || exit 1; done')

    def run(self):
        try:
            getattr(self, self.kind.does)(**self.kind.how)
        except Exception as error:
            self.check(False, f'{type(error).__name__}: {error}')
        finally:
            if self.machine:
                self.cut()
            # What is kept is what was said, and not the disks.
            for disk in glob.glob(f'{self.folder}/*.disk'):
                os.remove(disk)


def run(name, folder, built):
    machine = Machine(name, folder, *built)
    machine.run()
    with open(machine.said.name) as said:
        machine.last = [line.strip()[:160] for line in said][-60:]
    return machine


def main():
    parser = argparse.ArgumentParser(description=__doc__.split('\n\n')[0])
    parser.add_argument('--keep', help='keeps what each machine said here')
    parser.add_argument('machines', nargs='*', metavar='machine', help='all of them, unless some are named')
    asked = parser.parse_args()
    unknown = [name for name in asked.machines if name not in MACHINES]
    if unknown:
        parser.error(f'no machine is named {unknown[0]!r}: {"; ".join(MACHINES)}')
    with tempfile.TemporaryDirectory() as temporary:
        folder = os.path.abspath(asked.keep) if asked.keep else temporary
        os.makedirs(folder, exist_ok=True)
        built = image(temporary)
        began = time.monotonic()
        # More at once than there are processors would keep each other waiting.
        with concurrent.futures.ThreadPoolExecutor(os.cpu_count()) as pool:
            machines = list(pool.map(lambda name: run(name, folder, built), asked.machines or MACHINES))
    for machine in machines:
        how = f': {machine.how}' if machine.how else ''
        print(f'{"FAILED" if machine.failed else "ok":7}{machine.name}{how}')
        for what in machine.failed:
            print(f'       {what}')
        if machine.failed:
            print('       It last said:', *machine.last, sep='\n         ')
    print(f'in {time.monotonic() - began:.0f} seconds')
    sys.exit(any(machine.failed for machine in machines))


if __name__ == '__main__':
    main()
