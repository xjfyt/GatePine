"""Offline checks for the isolated image exercise. No Docker daemon is needed."""

import argparse
import contextlib
import io
import json
import os
from pathlib import Path
import struct
import sys
import tarfile
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from scripts import verify_compact as verify
sys.path.pop(0)


def image(size=50, **changes):
    config = dict(User="10001:10001", WorkingDir="/data", Volumes={"/data": {}},
                  Env=["GATEPINE_ADMIN=0.0.0.0:9080", "GATEPINE_DATA_DIR=/data"],
                  Entrypoint=["/usr/local/bin/gatepine"],
                  ExposedPorts=dict.fromkeys(("9080/tcp", "8080/tcp", "8443/tcp", "9000/tcp", "9000/udp")))
    return dict(Id=f"sha256:{size}", Architecture="arm64", Os="linux", Size=size, Config={**config, **changes})


def archive(name, mode=tarfile.REGTYPE):
    data = io.BytesIO()
    with tarfile.open(fileobj=data, mode="w") as stream:
        entry = tarfile.TarInfo(name)
        entry.type = mode
        entry.size = 4
        stream.addfile(entry, io.BytesIO(b"test"))
    return data.getvalue()


class Compact(unittest.TestCase):
    def setUp(self):
        with patch.object(verify, "endpoint", return_value="unix:///test.sock"):
            self.lab = verify.Lab()
        self.args = argparse.Namespace(standard="standard", compact="compact", helper="helper")

    def test_only_local_images_and_engine(self):
        with patch.dict(os.environ, {"DOCKER_HOST": "tcp://elsewhere.invalid"}, clear=True):
            with self.assertRaises(RuntimeError):
                verify.endpoint()
        for arg in ("--help", ".", "image name", "image\nid"):
            with self.assertRaises(argparse.ArgumentTypeError):
                verify.image(arg)
        self.assertEqual(verify.image("gatepine:compact"), "gatepine:compact")

    def test_contract_accepts_missing_cmd_and_rejects_drift(self):
        verify.contract(image())
        for changes in (dict(Cmd=["sh"]), dict(Volumes={"/": {}}), dict(User="0"), dict(Entrypoint=[]),
                        dict(Env=[]), dict(ExposedPorts=None), dict(WorkingDir="/")):
            with self.assertRaises(RuntimeError):
                verify.contract(image(**changes))
        with self.assertRaises(RuntimeError):
            verify.contract({**image(), "Architecture": "other"})

    def test_image_files_are_read_in_memory_only(self):
        path = verify.PATHS[0]
        self.assertEqual(verify.contents(archive("gatepine"), path), b"test")
        for data in (archive("../gatepine"), archive("gatepine", tarfile.SYMTYPE)):
            with self.assertRaises(RuntimeError):
                verify.contents(data, path)

    def test_dpkg_manifest_accepts_only_matching_multiarch_suffixes(self):
        packages = "base-files 12\nlibc6{0} 2.36\nlibgcc-s1{0} 12\nca-certificates 2023\ntzdata 2026\n"
        for architecture in ("amd64", "arm64"):
            verify.manifest(packages.format("").encode(), architecture)
            verify.manifest(packages.format(":" + architecture).encode(), architecture)
        for bad in (packages.format(":arm64"), packages.format(":unknown"),
                    packages.format("").replace("libc6", "other"), "libc6:amd64\n"):
            with self.assertRaises(RuntimeError):
                verify.manifest(bad.encode(), "amd64")

    def test_loopback_dns_fixture_only_answers_the_private_query(self):
        question = b"\x00\x01\x01\x00\x00\x01" + bytes(6) + verify.FixtureDNS.name
        for kind in (1, 28):
            sock, server = Mock(), Mock()
            request = question + struct.pack("!HH", kind, 1)
            verify.FixtureDNS((request, sock), ("127.0.0.1", 12345), server)
            response, addr = sock.sendto.call_args.args
            self.assertEqual(addr, ("127.0.0.1", 12345))
            self.assertEqual(response[:2], request[:2])
            self.assertEqual(response[12:len(request)], request[12:])
            self.assertEqual(server.queried.set.called, kind == 1)
            self.assertEqual(len(response) - len(request), 16 if kind == 1 else 0)
        sock = Mock()
        for payload in (b"", request[:7], request.replace(b"origin", b"others")):
            verify.FixtureDNS((payload, sock), ("127.0.0.1", 12345), Mock())
        sock.sendto.assert_not_called()

    def test_private_helper_mounts_and_input(self):
        self.lab.cli = Mock()
        for phase in ("first", "recreate", "fallback"):
            self.lab.probe("gate", phase, "fixture", b"generated")
            call = self.lab.cli.call_args
            self.assertNotIn("generated", " ".join(call.args))
            self.assertEqual(call.kwargs["data"], b"generated")
            self.assertIn("--network=container:gate", call.args)
            for arg in ("--pull=never", "--read-only", "--cap-drop=ALL", "--user=10001:10001"):
                self.assertIn(arg, call.args)
            binds = [v for v in call.args if v.startswith("type=bind")]
            self.assertEqual(len(binds), 2)
            self.assertTrue(all(v.endswith(".py,readonly") for v in binds))
            volume, = [v for v in call.args if v.startswith("type=volume")]
            self.assertEqual(volume.endswith(",readonly"), phase != "first")

    def test_machine_mismatch_stops_before_volume_creation(self):
        self.lab.cli = Mock()
        for variant in (image(120), {**image(), "Architecture": "amd64"}):
            self.lab.cli.return_value = json.dumps([image(100), variant, image()])
            with self.assertRaises(RuntimeError):
                self.lab.exercise(self.args)
        self.assertTrue(all(c.args[:2] == ("image", "inspect") for c in self.lab.cli.call_args_list))

    def test_failure_and_cleanup_scope(self):
        def cli(*args, **_):
            if args[:2] == ("image", "inspect"):
                return json.dumps([image(100), image(50), image(200)])
            return b""

        self.lab.cli = Mock(side_effect=cli)
        self.lab.resources = Mock(side_effect=[[], [], [self.lab.tag], ["ours"], [self.lab.tag], [], []])
        self.lab.launch = Mock(side_effect=[["app", "ca"], ["app", "ca"], ["app", "other"]])
        with contextlib.redirect_stdout(io.StringIO()), self.assertRaisesRegex(RuntimeError, "CA bundle"):
            self.lab.exercise(self.args)
        self.assertEqual([x.args[1] for x in self.lab.launch.call_args_list],
                         ["first", "recreate", "fallback"])
        self.lab.cli.assert_any_call("rm", "-f", "ours")
        self.lab.cli.assert_any_call("volume", "rm", self.lab.tag)

    def test_failure_does_not_echo_output(self):
        result = Mock(returncode=1, stdout=b"untrusted", stderr=b"CHECK site\nuntrusted\n")
        with patch.object(verify.subprocess, "run", return_value=result), self.assertRaises(RuntimeError) as error:
            verify.command(["docker", "test"])
        self.assertIn("site", str(error.exception))
        self.assertNotIn("untrusted", str(error.exception))


if __name__ == "__main__":
    unittest.main()
