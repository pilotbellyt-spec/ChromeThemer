"""Verify inspect/apply/restore on disposable PAK copies. Requires Python 3.14+."""

import argparse
from compression import zstd
import json
from pathlib import Path
import shutil
import struct
import subprocess
import tempfile


def resources(data):
    version = struct.unpack_from("<I", data)[0]
    if version == 5:
        count, aliases = struct.unpack_from("<HH", data, 8)
        header = 12
    elif version == 4:
        count = struct.unpack_from("<I", data, 4)[0]
        aliases, header = 0, 9
    else:
        raise ValueError(f"Unsupported PAK version: {version}")
    entries = [struct.unpack_from("<HI", data, header + 6 * i) for i in range(count + 1)]
    result = {
        resource_id: data[start:entries[i + 1][1]]
        for i, (resource_id, start) in enumerate(entries[:-1])
    }
    for i in range(aliases):
        resource_id, index = struct.unpack_from("<HH", data, header + 6 * (count + 1) + 4 * i)
        result[resource_id] = result[entries[index][0]]
    return result


def verify(cli, source):
    with tempfile.TemporaryDirectory(prefix="chromethemer-pak-") as directory:
        root = Path(directory)
        archive = root / "resources.pak"
        shutil.copyfile(source, archive)
        original = archive.read_bytes()
        original_resources = resources(original)
        theme = root / "theme"
        theme.mkdir()
        css = ":host { --chromethemer-regression: 1; }"
        script = "globalThis.chromethemerRegression = true;"
        (theme / "userChrome.css").write_text(css, encoding="utf-8")
        (theme / "userChrome.js").write_text(script, encoding="utf-8")

        def run(*args):
            result = subprocess.run([str(cli), *map(str, args)], check=True, capture_output=True, text=True)
            return json.loads(result.stdout)

        inspected = run("inspect", archive)
        module_id = inspected["moduleId"]
        assert original_resources[module_id].startswith(b"\x28\xb5\x2f\xfd")
        run("apply", archive, theme, "--allow-unsafe-theme-files")
        patched_resources = resources(archive.read_bytes())
        assert patched_resources.keys() == original_resources.keys()
        assert [key for key in original_resources if original_resources[key] != patched_resources[key]] == [module_id]
        # Decode independently from Rust to verify Chrome can read the stored frame.
        patched = zstd.decompress(patched_resources[module_id]).decode("utf-8")
        assert zstd.get_frame_info(patched_resources[module_id]).decompressed_size == len(patched.encode("utf-8"))
        assert patched.startswith("/* ChromeThemer bootstrap v1 */")
        assert "--chromethemer-regression" in patched and script in patched
        assert zstd.decompress(original_resources[module_id]).decode("utf-8") in patched
        assert run("inspect", archive)["state"] == "applied"
        run("restore", archive)
        assert archive.read_bytes() == original
        print(f"PASS: {source}: module {module_id}, only app module changed, Zstandard decoded, restore exact")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path)
    parser.add_argument("pak", nargs="+", type=Path)
    args = parser.parse_args()
    for pak in args.pak:
        verify(args.cli.resolve(), pak.resolve())
