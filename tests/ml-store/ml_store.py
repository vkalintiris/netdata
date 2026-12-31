#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""The store of trained models (ml.db): what goes in, what comes back, what stays when something fails.

    ml_store.py AGENT                       compare with reference.txt
    ml_store.py AGENT --reference AGENT     compare with another Agent, which shows every difference
    ml_store.py AGENT --update              write reference.txt
    ml_store.py AGENT --print [NAME...]     print the whole output

AGENT is a netdata with ML, built with CMAKE_BUILD_TYPE=Debug: `netdata -W mlstoretest DIRECTORY` plays the calls.
"""
import argparse, contextlib, difflib, hashlib, itertools, math, os, pathlib, resource, shutil, sqlite3, struct, subprocess, sys, tempfile, threading

HERE = pathlib.Path(__file__).resolve().parent
NOW = 1_800_000_000
# as the Agent has them by default
MODELS, TRAIN_EVERY, TOO_OLD = 18, 3 * 3600, 7 * 86400
SPAN = MODELS * TRAIN_EVERY  # how far back models are loaded
COLUMNS = ["dim_id", "after", "before", "min_dist", "max_dist", *(f"c{c}{i}" for c in range(2) for i in range(6))]
# the table of every release since v1.39.0
TABLE = ("CREATE TABLE IF NOT EXISTS models(    dim_id BLOB, after INT, before INT,    min_dist REAL, max_dist REAL,"
         "    c00 REAL, c01 REAL, c02 REAL, c03 REAL, c04 REAL, c05 REAL,"
         "    c10 REAL, c11 REAL, c12 REAL, c13 REAL, c14 REAL, c15 REAL,    PRIMARY KEY(dim_id, after));")


class Random:
    """splitmix64: the same numbers with every version of Python"""
    def __init__(self, seed): self.state = seed
    def bits(self):
        self.state = (self.state + 0x9E3779B97F4A7C15) % 2**64
        z = self.state
        z = (z ^ (z >> 30)) * 0xBF58476D1CE4E5B9 % 2**64
        z = (z ^ (z >> 27)) * 0x94D049BB133111EB % 2**64
        return z ^ (z >> 31)
    def below(self, n): return self.bits() % n
    def among(self, items): return items[self.below(len(items))]
    def shuffled(self, items):
        items = list(items)
        for i in range(len(items) - 1, 0, -1):
            j = self.below(i + 1)
            items[i], items[j] = items[j], items[i]
        return items
    def number(self):  # as a trained model has them
        return struct.unpack("<d", struct.pack("<Q", (1023 - 20 + self.below(40)) << 52 | self.bits() >> 12))[0] * self.among([1, -1])


def bits(value): return f"{struct.unpack('<Q', struct.pack('<d', value))[0]:016x}"


SPECIAL = {
    "NaN": "7ff8000000000000", "-NaN": "fff8000000000000", "NaN with a payload": "7ff8dead0000beef", "signalling NaN": "7ff0000000000001",
    "inf": bits(math.inf), "-inf": bits(-math.inf), "0": bits(0.0), "-0": bits(-0.0),
    "least denormal": "0000000000000001", "-denormal": "800fffffffffffff", "largest denormal": "000fffffffffffff", "least normal": "0010000000000000",
    "largest": "7fefffffffffffff", "-largest": "ffefffffffffffff", "1 + eps": "3ff0000000000001", "0.1": bits(0.1), "1": bits(1.0), "-3": bits(-3.0),
    "2^47": bits(2.0**47), "2^53": bits(2.0**53), "2^53 + 2": bits(2.0**53 + 2), "2^63": bits(2.0**63), "-2^63": bits(-2.0**63), "1e22": bits(1e22), "float": bits(struct.unpack("<f", struct.pack("<f", 0.1))[0]),
}


def dimension(number): return f"{number:08x}-1111-4222-8333-{number * 7919 % 2**48:012x}"


class Store:
    """One directory with an ml.db, and the Agent that has it open"""
    def __init__(self, program, directory, seed):
        self.program, self.directory, self.random, self.lines, self.agent = program, directory, Random(seed), [], None
        self.file = directory / "ml.db"
        directory.mkdir(parents=True)

    def note(self, text): self.lines.append(f"# {text}")

    # -- the calls
    def start(self, now=NOW, models=MODELS, train_every=TRAIN_EVERY, too_old=TOO_OLD, writes=resource.RLIM_INFINITY):
        # with SIGXFSZ ignored, as Python has it, a write over the limit of limit_writes() fails and does not kill
        self.agent = subprocess.Popen([self.program, "-W", "mlstoretest", self.directory], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
                                      stderr=open(self.directory.parent / f"{self.directory.name}.log", "a"), restore_signals=False, umask=0o022)
        self.limit_writes(writes)
        self.call(f"config {models} {train_every} {too_old}")
        self.clock(now)
        self.call("open")

    def call(self, line):
        self.agent.stdin.write(line + "\n")
        self.agent.stdin.flush()
        while (answer := self.agent.stdout.readline().rstrip("\n")) != ".":
            if not answer or answer.startswith("cannot play"):
                raise RuntimeError(f"{self.directory.name}: the Agent ended with {self.agent.wait()} at '{line}' {answer}")
            self.lines.append(answer.split(" unusable=")[0])  # which older Agents say too

    def clock(self, now):
        self.now = now
        self.call(f"clock {now}")

    def add(self, number, after, before, values=None):
        values = values or [bits(self.random.number()) for _ in range(14)]
        self.call(f"add {dimension(number)} {after} {before} {' '.join(values)}")

    def flush(self, thread=0): self.call(f"flush {thread}")

    def load(self, *numbers):
        for number in numbers:
            self.lines.append(f"dimension {number}")
            self.call(f"load {dimension(number)}")

    def stop(self, before=None):
        self.call("close" if before is None else f"close-before {before}")
        self.agent.stdin.close()
        if self.agent.wait() != 0:
            raise RuntimeError(f"{self.directory.name}: the Agent ended with {self.agent.returncode}")
        self.agent.stdout.close()

    def kill(self):
        self.agent.kill()
        self.agent.wait()
        self.agent.stdin.close()
        self.agent.stdout.close()

    def restart(self, **settings):
        self.stop()
        self.start(**settings)

    # -- the disk
    def limit_writes(self, size): resource.prlimit(self.agent.pid, resource.RLIMIT_FSIZE, (size, resource.RLIM_INFINITY))

    def empty(self):
        shutil.rmtree(self.directory)
        self.directory.mkdir()

    def sql(self, *statements):
        database = sqlite3.connect(self.file, isolation_level=None)
        for statement in statements:
            database.execute(*statement) if isinstance(statement, tuple) else database.execute(statement)
        database.close()

    def files(self):
        for path in sorted(self.directory.iterdir()):
            name = path.name
            if name.startswith("ml.db.bad."):
                name = f"{name[:-6]}UUUUUU"  # each look at the clock adds a microsecond
            self.lines.append(f"file {name} {path.lstat().st_mode:o}")

    @contextlib.contextmanager
    def copy(self):
        """what a new reader of the files sees, without a lock on them"""
        with tempfile.TemporaryDirectory(dir=self.directory.parent) as directory:
            for name in ("ml.db", "ml.db-wal"):
                if (self.directory / name).is_file():
                    shutil.copyfile(self.directory / name, f"{directory}/{name}")
            database = sqlite3.connect(f"{directory}/ml.db")
            database.text_factory = bytes
            yield database, lambda sql: database.execute(sql).fetchone()[0]
            database.close()

    def dump(self):
        """every table, bit by bit"""
        with self.copy() as (database, one):
            self.lines.append("ml.db " + " ".join(f"{p}={shown(one(f'PRAGMA {p}'))}" for p in ("user_version", "auto_vacuum", "journal_mode", "page_size", "integrity_check")))
            for kind, name, sql in database.execute("SELECT type, name, sql FROM sqlite_schema ORDER BY type, name").fetchall():
                self.lines.append(f"{kind.decode()} {name.decode()}: {(sql or b'').decode()}")
                if kind == b"table":
                    for row in database.execute(f'SELECT rowid, * FROM "{name.decode()}" ORDER BY rowid'):
                        self.lines.append("  " + " ".join(shown(value) for value in row))

    def dump_digest(self):
        begin = len(self.lines)
        self.dump()
        text = "\n".join(self.lines[begin:])
        self.lines[begin:] = [f"dump of {len(self.lines) - begin} lines {hashlib.sha256(text.encode()).hexdigest()}"]

    def pages(self):
        with self.copy() as (_, one):
            self.lines.append(f"rows={one('SELECT COUNT(*) FROM models')} pages={one('PRAGMA page_count')} free={one('PRAGMA freelist_count')}")


def shown(value):
    if value is None: return "NULL"
    if isinstance(value, int): return str(value)
    if isinstance(value, float): return "r" + bits(value)
    return ("x" + value.hex()) if not value.isascii() or len(value) == 16 else "'" + value.decode() + "'"


# ----------------------------------------------------------------------------------------------------------------------
# the scenarios

def numbers(s):
    """each special number in each column"""
    special = list(SPECIAL.values())
    s.start()
    for i, name in enumerate(SPECIAL):
        s.note(f"dimension {i} begins with {name}")
        s.add(i, NOW - 7200, NOW - 3600, [special[(i + column) % len(special)] for column in range(14)])
    s.flush()
    s.load(*range(len(special)))
    s.dump()
    s.restart()
    s.load(*range(len(special)))
    s.stop()


def times(s):
    """0, before 1970, future, over 32 bits, over what a double can count: from a training, and as an older Agent has stored them"""
    pairs = [(0, 0), (0, 1), (1, 0), (-1, 5), (-5, -1), (NOW, NOW), (NOW + 1, NOW + 2), (NOW + 10**9, NOW + 10**9), (2**31, 2**32 + 1), (2**53 + 1, 2**53 + 3), (2**63 - 1, 2**63 - 1), (NOW, 0)]
    s.start(now=SPAN + 1000)
    for i, (after, before) in enumerate(pairs):
        s.add(i, after, before)
        s.add(100, after + 1 if after < 2**63 - 1 else after, before)
    s.flush()
    old = [*pairs, (5, -1), (2**32 - 2, 2**32 - 1), (2**32 - 1, 2**32), (2**32, 2**32 + 1)]
    s.sql(*(row(s, 200 + i, after, before) for i, (after, before) in enumerate(old)))
    s.dump()
    everything = [*range(len(pairs)), 100, *range(200, 200 + len(old))]
    for now in (0, 1, SPAN - 1, SPAN, SPAN + 1, NOW, NOW + 10**9 + SPAN, 2**33):
        s.note(f"clock {now}")
        s.clock(now)
        s.load(*everything)
    s.stop()


def limits(s):
    """many models of a dimension, in any order, over several transactions; one with the same time replaces the other"""
    s.start(models=5, train_every=3600)
    span = 5 * 3600
    for i in s.random.shuffled(range(40)):
        s.add(1, NOW - span + i * 400, NOW - span + i * 400 + 3000)
        if s.random.below(5) == 0:
            s.flush()
    # one less than the limit, the limit, one more
    for number, count in ((2, 4), (3, 5), (4, 6), (5, 1)):
        for i in range(count):
            s.add(number, NOW - 9000 + i * 600, NOW - 8000 + i * 600)
    s.flush()
    s.load(1, 2, 3, 4, 5, 6)
    s.dump()

    s.note("the same dimension and time again")
    s.add(2, NOW - 9000, NOW - 10)
    s.add(3, NOW - 9000 + 600, NOW - 20)
    s.add(3, NOW - 9000 + 600, NOW - 30)
    s.flush()
    s.load(2, 3)
    s.dump()
    for models in (1, 3, 168):
        s.note(f"{models} models for each dimension")
        s.restart(models=models, train_every=3600)
        s.load(1, 2, 3, 4)
    s.stop()


def edges(s):
    """the second at which a model is still loaded, still kept"""
    s.start(models=4, train_every=3600)
    span = 4 * 3600
    for number, after in ((1, NOW - span - 1), (2, NOW - span), (3, NOW - span + 1)):
        s.add(number, after, NOW)
    # the last model of each dimension deletes those that ended before `before - span`
    for i, before in enumerate((NOW - span - 1, NOW - span, NOW - span + 1)):
        s.add(4, NOW - span + i, before)
        s.add(5, NOW - span + i, before)
    s.flush()
    s.add(4, NOW - 100, NOW)
    s.flush()
    s.load(1, 2, 3, 4, 5)
    s.dump()
    s.stop()


def prune(s):
    """each 64th transaction of a thread deletes models that are too old, as many as the thread has written since"""
    day = 86400
    s.start(now=NOW - 30 * day, too_old=day)
    for i in range(300):
        s.add(1000 + i * 37 % 300, NOW - 30 * day + i, NOW - 30 * day + i + 10)
    s.flush(3)
    s.restart(too_old=day)
    s.add(1, NOW - day - 1, NOW)
    s.add(2, NOW - day, NOW)
    s.add(3, NOW - day + 1, NOW)
    s.flush(3)
    s.dump()
    s.note("the first transaction of a thread deletes nothing, the 65th what 64 have written")
    for i in range(66):
        for thread, count in ((0, 2), (1, 1)):
            for j in range(count):
                s.add(10 + thread * 200 + i * 2 + j, NOW - 1000 + i, NOW - 500 + i)
            s.flush(thread)
        if i in (62, 63, 64):
            s.dump()
    for i in range(130):
        s.add(5, NOW - 400 + i, NOW - 300 + i)
        s.flush(2)
    s.load(1, 3, 5)
    s.dump()
    s.stop()


REFUSED = 666
def refuse(name, event, when, action="ABORT"):
    return f"CREATE TRIGGER refuse_{name} BEFORE {event} ON models WHEN {when} BEGIN SELECT RAISE({action}, 'refused by the test'); END"


def transactions(s):
    """all of a batch is stored or nothing, and the next one is not in the way of it"""
    s.start(models=4, train_every=3600, too_old=86400)
    def batch(first, after):
        for number in range(first, first + 5):
            s.add(number, after, after + 100)
    s.flush()
    s.note("no model waits: nothing was taken")
    batch(1, NOW - 90000)
    s.flush()
    s.dump()

    blob = lambda number: f"x'{dimension(number).replace('-', '')}'"
    for name, event, when, action in (
            ("insert", "INSERT", f"NEW.dim_id = {blob(3)}", "ABORT"),
            ("first", "INSERT", f"NEW.dim_id = {blob(1)}", "ABORT"),
            ("last", "INSERT", f"NEW.dim_id = {blob(5)}", "ABORT"),
            ("delete", "DELETE", f"OLD.dim_id = {blob(4)}", "ABORT"),
            ("insert_and_roll_back", "INSERT", f"NEW.dim_id = {blob(3)}", "ROLLBACK")):
        s.note(f"refused: {name}")
        s.sql(refuse(name, event, when, action))
        batch(1, NOW - 50)
        s.flush()
        s.load(1, 3, 5)
        s.note("another batch, which nothing refuses")
        s.add(REFUSED, NOW - 40, NOW)
        s.flush()
        s.load(REFUSED, 1)
        s.sql(f"DROP TRIGGER refuse_{name}")
        s.dump()
        s.restart(models=4, train_every=3600, too_old=86400)
        s.load(1, 3, 5, REFUSED)

    s.note("the clean-up is refused, at the 65th transaction of a thread")
    for i in range(64):
        s.add(50, NOW - 1000 + i, NOW)
        s.flush(1)
    s.sql(refuse("prune", "DELETE", f"OLD.after < {NOW - 86400}"))
    for _ in range(2):
        s.add(51, NOW - 30, NOW)
        s.flush(1)
        s.load(51)
    s.sql("DROP TRIGGER refuse_prune")
    s.add(52, NOW - 20, NOW)
    s.flush(1)
    s.load(51, 52)
    s.dump()
    s.stop()


def full_disk(s):
    """no write succeeds for a while"""
    s.start()
    s.add(1, NOW - 10, NOW)
    s.flush()
    s.limit_writes(0)
    for number in (2, 3):
        s.add(number, NOW - 10, NOW)
        s.flush()
    s.load(1, 2, 3)
    s.limit_writes(resource.RLIM_INFINITY)
    s.note("there is space again")
    s.add(4, NOW - 10, NOW)
    s.flush()
    s.load(1, 2, 3, 4)
    s.dump()
    s.note("a batch that is larger than the space")
    s.limit_writes(200_000)
    for i in range(1500):
        s.add(1000 + i, NOW - 10, NOW)
    s.flush()
    s.load(1, 1000, 2499)
    s.limit_writes(resource.RLIM_INFINITY)
    s.add(5, NOW - 10, NOW)
    s.flush()
    s.dump()
    s.note("it ends while the disk is full")
    s.limit_writes(0)
    s.add(6, NOW - 10, NOW)
    s.flush()
    s.stop()
    s.start()
    s.load(1, 4, 5, 6)
    s.stop()
    s.files()


def full_at_start(s):
    """a new ml.db cannot be written"""
    s.start(writes=0)
    s.add(1, NOW - 10, NOW)
    s.flush()
    s.load(1)
    s.stop()
    s.files()
    s.start()
    s.add(1, NOW - 10, NOW)
    s.flush()
    s.load(1)
    s.stop()
    s.files()


def locked(s):
    """another program writes to ml.db"""
    s.start()
    s.add(1, NOW - 10, NOW)
    s.flush()
    other = sqlite3.connect(s.file, isolation_level=None, check_same_thread=False)
    other.execute("BEGIN IMMEDIATE")
    s.note("for longer than the store waits")
    s.add(2, NOW - 10, NOW)
    s.flush()
    s.load(1, 2)
    s.note("for less")
    release = threading.Timer(0.3, lambda: other.execute("ROLLBACK"))
    release.start()
    s.add(3, NOW - 10, NOW)
    s.flush()
    release.join()
    s.load(1, 2, 3)
    s.stop()

    s.note("when the Agent starts")
    other.execute("BEGIN IMMEDIATE")
    s.start()
    s.load(1)
    other.execute("ROLLBACK")
    s.add(4, NOW - 10, NOW)
    s.flush()
    s.load(1, 4)
    s.stop()
    other.close()
    s.dump()
    s.files()


def read_only(s):
    """the file or the directory cannot be written"""
    for name, path, mode in (("the file is read-only", s.file, 0o444), ("nobody can read the file", s.file, 0), ("the directory is read-only", s.directory, 0o555)):
        s.note(name)
        s.empty()
        s.start()
        s.add(1, NOW - 10, NOW)
        s.flush()
        s.stop()
        usual = path.stat().st_mode
        path.chmod(mode)
        s.start()
        s.load(1)
        s.add(2, NOW - 10, NOW)
        s.flush()
        s.load(1, 2)
        s.stop()
        s.files()
        s.note("it can be written again")
        path.chmod(usual)
        s.start()
        s.load(1, 2)
        s.add(3, NOW - 10, NOW)
        s.flush()
        s.load(3)
        s.stop()
        s.files()


def filled(s, count=400):
    s.start()
    for i in range(count):
        s.add(i, NOW - 1000 + i % 7, NOW)
    s.flush()
    s.stop()


def damaged(s):
    """a damaged file is not used any more, and the next start sets it aside"""
    noise = lambda size: b"".join(struct.pack("<Q", s.random.bits()) for _ in range(size // 8))
    def all_pages(data): return data[:4096] + noise(len(data) - 4096)
    kinds = {
        "no database": lambda data: b"this is not a database\n" * 1000,
        "all pages but the first": all_pages,
        "cut in the middle": lambda data: data[:len(data) // 8192 * 4096],
        "empty": lambda data: b"",
        "less than a header": lambda data: data[:50],
    }
    for name, damage in kinds.items():
        for first in ("load", "flush"):
            s.note(f"{name}, the first call is {first}")
            s.empty()
            filled(s)
            data = damage(s.file.read_bytes())
            s.file.write_bytes(data)
            s.start()
            if first == "load":
                s.load(0, 399)
            # enough to touch most pages
            for i in range(400):
                s.add(i, NOW - 50, NOW - 1)
            s.flush()
            s.load(0, 1)
            s.stop()
            s.files()
            s.note("the next start")
            s.start(now=NOW + 60)
            s.load(0)
            s.add(1, NOW - 40, NOW)
            s.flush()
            s.load(1)
            s.stop()
            s.files()
            aside = list(s.directory.glob("ml.db.bad.*"))
            # the first page has the version, which each start writes
            s.note(f"set aside as it was: {[path.read_bytes()[4096:] == data[4096:] for path in aside]}")
            s.dump_digest()


def at_the_end(s):
    """models that wait for a full batch when the Agent ends"""
    s.start()
    s.add(1, NOW - 10, NOW)
    s.flush()
    s.add(1, NOW - 5, NOW + 5)
    s.add(2, NOW - 10, NOW)
    s.stop()
    s.dump()
    s.note("the last ones come while another program has the file")
    s.start()
    s.add(3, NOW - 10, NOW)
    other = sqlite3.connect(s.file, isolation_level=None)
    other.execute("BEGIN IMMEDIATE")
    s.stop()
    other.execute("ROLLBACK")
    other.close()
    s.start()
    s.load(1, 2, 3)
    s.stop()


def late_end(s):
    """the shutdown of the Agent is aborted after so many seconds: a model is stored only while 30 are left, and the file is closed while 10 are"""
    for number, (seconds, waits) in enumerate([(0, True), (29, True), (600, True), (29, False), (9, False)]):
        s.note(f"{seconds} seconds are left, {'a model waits' if waits else 'no model waits'}")
        s.start()
        if waits:
            s.add(number, NOW - 10, NOW)
        s.stop(before=seconds)
        s.files()
    s.start()
    s.load(0, 1, 2)
    s.stop()


def sentinel(s):
    """the file that asks the next start to set ml.db aside"""
    mark = s.directory / ".ml.db.delete"
    s.note("with ml.db, and the log of a killed Agent")
    s.start()
    s.add(1, NOW - 10, NOW)
    s.flush()
    s.kill()
    mark.touch()
    s.start(now=NOW + 1)
    s.load(1)
    s.add(2, NOW - 10, NOW)
    s.flush()
    s.stop()
    s.files()
    s.dump()
    s.note("without ml.db")
    s.file.unlink()
    mark.touch()
    s.start()
    s.add(3, NOW - 10, NOW)
    s.flush()
    s.load(3)
    s.stop()
    s.files()
    s.note("it cannot be removed")
    mark.mkdir()
    s.start()
    s.load(3)
    s.add(4, NOW - 10, NOW)
    s.flush()
    s.stop()
    s.files()
    mark.rmdir()
    s.start()
    s.load(3, 4)
    s.stop()
    s.note("ml.db is a directory")
    s.file.unlink()
    s.file.mkdir()
    s.start()
    s.add(5, NOW - 10, NOW)
    s.flush()
    s.load(5)
    s.stop()
    s.files()


def row(s, number, after=NOW - 100, before=NOW, **changed):
    values = dict(zip(COLUMNS, [bytes.fromhex(dimension(number).replace("-", "")), after, before, *(s.random.number() for _ in range(14))]))
    values.update(changed)
    return f"INSERT INTO models VALUES({','.join('?' * len(COLUMNS))})", list(values.values())


def old_files(s):
    """files of other releases. Version 1 is of v1.39 to v1.42, and only auto_vacuum was different; all of 2.x have version 2"""
    for version, vacuum, table in ((2, 2, True), (1, 0, True), (1, 2, True), (0, 0, True), (0, 0, False), (2, 2, False), (7, 2, True)):
        s.note(f"user_version {version}, auto_vacuum {vacuum}, {'with' if table else 'without'} the table")
        s.empty()
        s.sql(f"PRAGMA auto_vacuum={vacuum}", "PRAGMA journal_mode=WAL", *([TABLE, *(row(s, i) for i in range(3))] if table else []), f"PRAGMA user_version={version}")
        s.start()
        s.load(0, 1, 2)
        s.add(1, NOW - 20, NOW)
        s.flush()
        s.load(1)
        s.stop()
        s.dump()
        s.files()


def odd_rows(s):
    """each storage class in each column: a missing number is 0, a text counts as far as it is a number"""
    odd = {"NULL": None, "integer": 7, "real": 1.5, "large integer": 2**62 + 1, "large real": 1e300, "number in a text": "123", "text": "abc", "text that begins as a number": "12abc", "empty text": "", "blob": b"\x01\x02",
           "number in a blob": b"42"}
    statements, names = [], []
    for column in COLUMNS[1:]:
        for name, value in odd.items():
            statements.append(row(s, len(names), **{column: value}))
            names.append(f"{column}: {name}")
    s.start()
    s.stop()
    s.sql(*statements)
    # dimensions that are no blob of 16 bytes
    uuid = dimension(900)
    for value in (uuid, uuid.replace("-", ""), bytes.fromhex(uuid.replace("-", ""))[:15], bytes.fromhex(uuid.replace("-", "")) + b"\0", None, 5):
        s.sql(row(s, 900, dim_id=value))
    s.start()
    for number, name in enumerate(names):
        s.note(name)
        s.load(number)
    s.load(900)
    # all odd rows of one dimension at once, beside right ones
    s.sql(*(row(s, 901, after=after) for after in (NOW - 5, 1.5, NOW - 4.5, "abc", b"abc", None, None, NOW - 3)))
    s.load(901)
    s.add(901, NOW - 2, NOW + 10**6)
    s.flush()
    s.load(901)
    s.dump()
    s.stop()


def crash(s):
    """the Agent is killed: what a transaction has stored is there"""
    s.start()
    for i in range(3):
        s.add(i, NOW - 10, NOW)
        s.flush()
    s.add(3, NOW - 10, NOW)
    s.kill()
    s.files()
    s.start()
    s.load(0, 1, 2, 3)
    s.dump()
    s.kill()
    s.start()
    s.load(0, 1, 2, 3)
    s.stop()
    s.files()


def vacuum(s):
    """the file gets smaller after many models went, a part each minute"""
    s.start(models=1, train_every=3600)
    for i in range(4000):
        s.add(i % 40, NOW - 10**6 + i, NOW - 10**6 + i)
    s.flush()
    s.restart(models=1, train_every=3600)
    s.pages()
    for minute in range(8):
        for i in range(minute * 5, minute * 5 + 5):
            s.add(i, NOW, NOW)
        s.clock(NOW + minute * 30)
        s.flush()
        s.pages()
    s.stop()
    s.pages()


def random_run(s):
    """anything in any order"""
    r = s.random
    settings = dict(models=1 + r.below(6), train_every=3600 * (1 + r.below(3)), too_old=86400 * (1 + r.below(3)))
    s.note(f"{settings}")
    s.start(**settings)
    now, special = NOW, list(SPECIAL.values())
    span = settings["models"] * settings["train_every"]
    for _ in range(400):
        action = r.below(100)
        if action < 45:
            for _ in range(1 + r.below(12)):
                after = now + r.among([0, -span, -span - 1, -span + 1, -settings["too_old"], -r.below(3 * span + 1), -r.below(4 * 86400), r.below(5000)])
                values = [r.among(special) if r.below(8) == 0 else bits(r.number()) for _ in range(14)]
                s.add(r.below(25), after, after + r.among([0, 900, 21600, r.below(30000)]), values)
        elif action < 80: s.flush(r.below(4) if r.below(3) == 0 else 0)
        elif action < 90: s.load(r.below(25))
        elif action < 96:
            now += r.among([1, 30, 60, 3600, 40000])
            s.clock(now)
        else:
            s.kill() if r.below(2) else s.stop()
            s.dump()
            s.start(now=now, **settings)
            s.load(*range(25))
    s.flush()
    s.load(*range(25))
    s.stop()
    s.dump()


BROKEN = "the scenario cannot go on"  # as a difference is wanted, not a traceback, when a store leaves a lock behind or ends the Agent
SCENARIOS = [numbers, times, limits, edges, prune, transactions, full_disk, full_at_start, locked, read_only, damaged, at_the_end, late_end, sentinel, old_files, odd_rows, crash, vacuum]


def play(program, directory, seed=1, count=20, only=()):
    """The output of each scenario, by name. The directory must not exist."""
    directory = pathlib.Path(directory)
    scenarios = [(f.__name__, f, seed) for f in SCENARIOS] + [(f"random_{seed + i}", random_run, seed + i) for i in range(count)]
    outputs = {}
    for name, scenario, its_seed in scenarios:
        if only and name not in only:
            continue
        store = Store(program, directory / name, its_seed)
        try:
            scenario(store)
        except (RuntimeError, OSError, sqlite3.Error) as error:
            store.note(f"{BROKEN}: {error}")
        finally:
            if store.agent and store.agent.poll() is None:
                store.kill()
        outputs[name] = "\n".join(store.lines) + "\n"
    return outputs


def shortened(outputs):
    """as reference.txt has them: of the long ones a digest"""
    text = ""
    for name, output in outputs.items():
        lines = output.count("\n")
        text += f"== {name}, {lines} lines\n"
        text += output if lines <= 300 else f"sha256 {hashlib.sha256(output.encode()).hexdigest()}\n"
    return text


def difference(name, old, new):
    lines = difflib.unified_diff(old.splitlines(), new.splitlines(), f"{name}, reference", f"{name}, new", lineterm="", n=1)
    return "\n".join(itertools.islice(lines, 60))


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("agent")
    parser.add_argument("--reference")
    parser.add_argument("--update", action="store_true")
    parser.add_argument("--print", nargs="*", metavar="NAME")
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument("--count", type=int, default=20, help="random runs")
    a = parser.parse_args()
    if os.geteuid() == 0:
        sys.exit("not as root, who can write to a read-only file")

    with tempfile.TemporaryDirectory(prefix="ml-store-") as directory:
        new = play(os.path.abspath(a.agent), f"{directory}/new", a.seed, a.count, a.print or ())
        if a.print is not None:
            print("".join(f"== {name}\n{output}" for name, output in new.items()), end="")
            return
        if a.update:
            if broken := [name for name, output in new.items() if BROKEN in output]:
                sys.exit(f"not stored, these scenarios did not end: {broken}")
            (HERE / "reference.txt").write_text(shortened(new))
            return
        if a.reference:
            old = play(os.path.abspath(a.reference), f"{directory}/old", a.seed, a.count)
            if broken := [name for name, output in old.items() if BROKEN in output]:
                sys.exit(f"the reference did not end these scenarios: {broken}")
            pairs = [(name, old[name], new[name]) for name in new]
        else:
            if (a.seed, a.count) != (1, 20):
                sys.exit("reference.txt is for the default seed and count")
            pairs = [("reference.txt", (HERE / "reference.txt").read_text(), shortened(new))]
        failed = False
        for name, x, y in pairs:
            if x != y:
                failed = True
                print(difference(name, x, y))
        sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
