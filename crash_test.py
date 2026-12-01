import os
import random
import subprocess
import tempfile

BIN = "./target/release/tinykv"


def run_test(rounds=200):
    with tempfile.TemporaryDirectory() as tmpdir:
        db_path = os.path.join(tmpdir, "test.db")
        promises = {}

        for r in range(rounds):
            proc = subprocess.Popen(
                [BIN, db_path],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                text=True,
                bufsize=1,
            )

            writes = random.randint(5, 25)
            for i in range(writes):
                k = f"k_{random.randint(0, 50)}"
                v = f"val_{r}_{i}_{random.randint(1000, 9999)}"
                proc.stdin.write(f"set {k} {v}\n")
                proc.stdin.flush()
                resp = proc.stdout.readline().strip()
                if resp == "ok":
                    promises[k] = v

            # simulate abrupt crash
            proc.kill()
            proc.wait()

            # every 3rd round, corrupt or truncate tail to simulate power loss mid-write
            mode = r % 4
            if mode == 1 and os.path.exists(db_path):
                size = os.path.getsize(db_path)
                if size > 15:
                    # append a half-written record (torn write)
                    with open(db_path, "ab") as f:
                        f.write(b"\xde\xad\xbe\xef\x05\x00\x00\x00")
            elif mode == 2 and os.path.exists(db_path):
                size = os.path.getsize(db_path)
                if size > 15:
                    # append a valid-length record with a flipped byte
                    with open(db_path, "ab") as f:
                        f.write(b"\x00" * 13 + b"corrupt_tail_bytes")

            # restart and verify every acknowledged promise survived
            verify = subprocess.Popen(
                [BIN, db_path],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                text=True,
                bufsize=1,
            )
            for k, expected_v in promises.items():
                verify.stdin.write(f"get {k}\n")
                verify.stdin.flush()
                got = verify.stdout.readline().strip()
                assert got == expected_v, f"round {r}: key {k} expected {expected_v}, got {got}"

            if r % 20 == 0:
                verify.stdin.write("compact\n")
                verify.stdin.flush()
                assert verify.stdout.readline().strip() == "ok"

            verify.stdin.write("exit\n")
            verify.stdin.flush()
            verify.wait()

        print(f"passed {rounds} crash & recovery rounds ({len(promises)} keys verified)")


if __name__ == "__main__":
    run_test()