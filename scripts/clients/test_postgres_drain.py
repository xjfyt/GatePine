"""Pure tests for PostgreSQL stop-and-reconnect acceptance criteria."""

import contextlib
import io
import unittest
from unittest.mock import Mock, call, patch

import postgres_drain as drain


def driver(elapsed, code=0):
    child = Mock(returncode=code)
    child.communicate.return_value = (str(elapsed).encode(), None)
    return child


class PostgresDrain(unittest.TestCase):
    def test_fresh_local_fixture_only(self):
        with contextlib.redirect_stderr(io.StringIO()):
            for args in (["--server", "other"], ["--postgres-image", "postgres:latest"],
                         ["--runtime-image", "other"], ["--port", "1234"]):
                with self.subTest(args=args), self.assertRaises(SystemExit):
                    drain.arguments(["--binary", "unused", *args])
        with patch.object(drain, "Docker") as docker, self.assertRaisesRegex(RuntimeError, "ELF"):
            drain.execute(None, io.BytesIO(b"invalid"), "unused")
        docker.assert_not_called()

    def test_shutdown_must_exit_cleanly_in_the_expected_window(self):
        self.assertEqual(drain.closed(driver(0.81)), 0.81)
        self.assertEqual(drain.closed(driver(3.04), timeout=True), 3.04)
        for elapsed, code, timeout in [(10, 0, False), (3, 1, True), (1, 0, True),
                                       (6, 0, True), (0, -15, False)]:
            with self.subTest(elapsed=elapsed, code=code, timeout=timeout), self.assertRaises(RuntimeError):
                drain.closed(driver(elapsed, code), timeout=timeout)

    def test_stop_observes_the_mutation_then_both_listeners(self):
        lab = drain.PostgresLab(Mock(), {}, "postgres")
        case, child = Mock(), Mock()
        lab.expect = Mock()
        case.local.side_effect = ["0", "1"]
        lab.execute = Mock(side_effect=["busy", "released"])
        with patch("run.time.sleep"):
            lab.stop(child, case)
        lab.expect.assert_called_once_with(1, 0)
        self.assertEqual(case.local.call_args_list, [call("a", drain.HELD)] * 2)
        child.stdin.write.assert_called_once_with(b"stop\n")
        child.stdin.flush.assert_called_once_with()
        self.assertEqual(lab.execute.call_args_list, [call("gateway", drain.RELEASED)] * 2)

    def fixture(self, held="1"):
        lab = drain.PostgresLab(Mock(), {}, "postgres")
        case, commit, expire = Mock(), Mock(), Mock()
        case.local.side_effect = [held, "0"]
        lab.start = Mock(side_effect=[driver(1), driver(3.03), driver(0.1)])
        lab.stop = Mock()
        lab.expect = Mock()
        lab.session = Mock(side_effect=[contextlib.nullcontext(commit), contextlib.nullcontext(expire)])
        return lab, case, commit, expire

    def test_overlap_commit_timeout_and_final_reconnect(self):
        lab, case, commit, expire = self.fixture()
        result = lab.transactions(case)
        self.assertEqual(lab.start.call_args_list, [call("commit", 10), call("expiry", 3),
                                                   call("reconnect", 0)])
        self.assertEqual(case.verify.call_args_list, [call("a", n) for n in (0, 0, 1, 1)])
        self.assertEqual(case.local.call_args_list, [call("a", drain.HELD), call("a", drain.IDLE)])
        commit.assert_called_once_with()
        expire.assert_called_once_with(interrupted=True)
        lab.expect.assert_called_with(0, 0)
        self.assertEqual(result["afterTimeout"], result["afterCommit"])

    def test_lost_old_transaction_cannot_count_as_a_successful_handoff(self):
        lab, case, commit, expire = self.fixture("0")
        with self.assertRaisesRegex(RuntimeError, "not held"):
            lab.transactions(case)
        commit.assert_not_called()
        expire.assert_not_called()


if __name__ == "__main__":
    unittest.main()
