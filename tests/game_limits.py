"""Run python3 tests/game_limits.py target/release/nekogen."""

import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


def mock_engine(mode):
    for line in sys.stdin:
        cmd = line.strip()
        if cmd == "uci":
            print("uciok", flush=True)
        elif cmd == "isready":
            print("readyok", flush=True)
        elif cmd.startswith("go "):
            if mode == "crash":
                return
            if mode == "stop":
                # Keep the last reserved game in progress until the monitor stops it.
                Path("STOP").touch()
                continue
            score = 700 if mode == "discard" else 0
            print(f"info depth 1 score cp {score}\nbestmove e2e4", flush=True)
        elif cmd == "stop":
            print("bestmove e2e4", flush=True)
        elif cmd == "quit":
            return


class GameLimits(unittest.TestCase):
    def check_run(self, threads, limit, mode="play", reason="max_games", positions=None):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            engine_args = [str(Path(__file__).resolve()), "--mock", mode]
            (root / "test.toml").write_text(f"""
                [game]
                variant = "standard"
                random_plies = 0
                random_balance_max_cp = 600
                [filter]
                min_ply = 0
                [adjudication]
                max_plies = 1
                [[engines]]
                name = "Mock"
                path = {json.dumps(sys.executable)}
                args = {json.dumps(engine_args)}
            """)
            args = [binary, "run", "--config", "test.toml", "--threads", str(threads),
                    "--max-games", str(limit), "--stop-file", "STOP"]
            if positions is not None:
                args.extend(["--max-positions", str(positions)])
            process = subprocess.run(args, cwd=root, stdin=subprocess.DEVNULL,
                                     capture_output=True, timeout=10)
            self.assertEqual(process.returncode, 0, process.stderr)
            (metadata,) = (root / "output").glob("*.meta.json")
            meta = json.loads(metadata.read_text())
            self.assertEqual(meta["stop_reason"], reason)
            games = (positions or limit) if mode == "play" else 0
            self.assertEqual(meta["total_games"], games)
            self.assertEqual(meta["total_positions"], games)
            self.assertEqual((root / meta["data_file"]).stat().st_size, 32 * games)
            self.assertEqual(meta["crashed_games"], limit if mode == "crash" else 0)
            self.assertEqual(meta["discarded_unbalanced"], limit if mode == "discard" else 0)

    def test_game_limits(self):
        for threads, limit in [(1, 1), (2, 1), (2, 2), (2, 5)]:
            with self.subTest(threads=threads, limit=limit):
                self.check_run(threads, limit)

    def test_failed_attempts_consume_slots(self):
        for mode in ["discard", "crash"]:
            with self.subTest(mode=mode):
                self.check_run(2, 3, mode)

    def test_stop_file_during_last_game(self):
        self.check_run(2, 1, mode="stop", reason="stop_file")

    def test_zero_means_unlimited(self):
        self.check_run(1, 0, reason="max_positions", positions=3)


if __name__ == "__main__":
    if sys.argv[1:2] == ["--mock"]:
        mock_engine(sys.argv[2])
    else:
        binary = Path(sys.argv.pop(1) if len(sys.argv) > 1 else "target/release/nekogen").resolve()
        unittest.main()
