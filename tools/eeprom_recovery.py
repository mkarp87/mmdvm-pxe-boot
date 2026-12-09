#!/usr/bin/env python3
"""Build only the files for an unsigned Raspberry Pi EEPROM recovery card.

The official rpi-eeprom-config tool and the matching recovery bundle are
operator-provided. Nothing in this module accesses a Pi or flashes EEPROM.
"""

import argparse
import hashlib
from pathlib import Path
import re
import subprocess
import sys
import time

ORDERS = {"0xf21", "0xf12", "0xf241"}
MODELS = {"pi4": (2711, 512 * 1024), "pi5": (2712, 2 * 1024 * 1024)}
KEYS = ("BOOT_ORDER", "TFTP_FILE_TIMEOUT", "NET_BOOT_MAX_RETRIES")


def digest(data):
    return hashlib.sha256(data).hexdigest()


def profile(order, timeout, retries):
    if order not in ORDERS or not 5000 <= timeout <= 600000 or not 0 <= retries <= 10:
        raise ValueError("unsupported boot order, file timeout or retry count")
    return dict(zip(KEYS, (order, str(timeout), str(retries))))


def text_config(raw):
    text = raw.decode("utf-8").rstrip("\x00").replace("\r\n", "\n")
    if len(text.encode("utf-8")) > 4076 or any(
        ord(c) < 32 and c not in "\t\n" for c in text
    ):
        raise ValueError("invalid or oversized EEPROM config")
    if not any("=" in line and not line.lstrip().startswith("#") for line in text.splitlines()):
        raise ValueError("EEPROM image has no readable configuration")
    return text


def rewrite_config(text, wanted):
    """Preserve unrelated options; refuse to override conditional or signed boot."""
    result = []
    unconditional = True
    for line in text.splitlines():
        setting = line.split("#", 1)[0].strip()
        if setting.startswith("["):
            unconditional = setting.lower() == "[all]"
        key, sep, value = setting.partition("=")
        key = key.strip().upper()
        if sep and key in {"SIGNED_BOOT", "SECURE_BOOT"} and value.strip() not in {"0", "0x0"}:
            raise ValueError("signed/secure boot is not supported by this utility")
        if sep and key in wanted:
            if not unconditional:
                raise ValueError(f"conditional {key} requires manual editing")
            # All old unconditional instances are removed to avoid duplicates.
            continue
        result.append(line)
    result.extend(["", "[all]", "# DMRBOOT recovery profile"])
    result.extend(f"{key}={value}" for key, value in wanted.items())
    new = "\n".join(result) + "\n"
    if len(new.encode("utf-8")) > 4076:
        raise ValueError("new config exceeds the EEPROM configuration limit")
    return new


def verified_signature(raw, image, soc):
    lines = raw.decode("ascii").splitlines()
    if not lines or not re.fullmatch(r"[0-9a-fA-F]{64}", lines[0].strip()):
        raise ValueError("invalid pieeprom.sig checksum")
    if lines[0].strip().lower() != digest(image):
        raise ValueError("pieeprom.bin does not match the supplied pieeprom.sig")
    has_timestamp = False
    has_target = False
    for line in lines[1:]:
        if not line.strip():
            continue
        if re.fullmatch(r"ts:\s*\d+", line.strip()):
            has_timestamp = True
            continue
        match = re.fullmatch(r"target-soc:\s*(2711|2712)", line.strip())
        if match and int(match.group(1)) == soc:
            has_target = True
            continue
        raise ValueError("unsupported signature metadata or incorrect target SoC")
    return has_timestamp, has_target


def official_tool(tool, *args):
    proc = subprocess.run(
        [sys.executable, str(tool), *(str(arg) for arg in args)],
        capture_output=True,
        timeout=20,
        check=False,
    )
    if proc.returncode:
        raise ValueError("official EEPROM config tool failed: " + proc.stderr.decode("utf-8", "replace")[-1000:])
    return proc.stdout


def prepare(tool, source, output, model, order, timeout, retries):
    wanted = profile(order, timeout, retries)
    soc, size = MODELS[model]
    image = source / "pieeprom.bin"
    recovery = source / "recovery.bin"
    signature = source / "pieeprom.sig"
    if image.stat().st_size != size:
        raise ValueError(f"EEPROM image size does not match {model} ({size} bytes required)")
    if not 0 < recovery.stat().st_size <= 4 * 1024 * 1024:
        raise ValueError("missing or oversized recovery.bin")
    if not 0 < signature.stat().st_size <= 4096:
        raise ValueError("invalid signature size")
    original = image.read_bytes()
    has_timestamp, has_target = verified_signature(signature.read_bytes(), original, soc)
    old_config = text_config(official_tool(tool, image))
    new_config = rewrite_config(old_config, wanted)
    output.mkdir(exist_ok=False)
    # This is intentionally not called config.txt: that filename has special
    # meaning to the recovery firmware and can program OTP/write-protect bits.
    conf = output / "BOOTCONF.TXT"
    conf.write_text(new_config, encoding="utf-8")
    (output / "ORIGCONF.TXT").write_text(old_config, encoding="utf-8")
    new_image = output / "pieeprom.bin"
    official_tool(tool, "--config", conf, "--out", new_image, image)
    if new_image.stat().st_size != size:
        raise ValueError("official tool returned an unexpected EEPROM image size")
    # Verify the actual modified image using the upstream reader, not merely
    # the temporary configuration file we just wrote.
    observed = text_config(official_tool(tool, new_image))
    if observed.strip() != new_config.strip():
        raise ValueError("EEPROM config readback did not match the requested settings")
    (output / "recovery.bin").write_bytes(recovery.read_bytes())
    new_sha = digest(new_image.read_bytes())
    # Preserve the release's signature metadata format for older recovery
    # firmware. The checksum is not a cryptographic authenticity signature.
    lines = [new_sha]
    if has_timestamp or has_target:
        lines.append(f"ts: {int(time.time())}")
    if has_target:
        lines.append(f"target-soc: {soc}")
    (output / "pieeprom.sig").write_text("\n".join(lines) + "\n", encoding="ascii")
    (output / "README.TXT").write_text(
        f"DMRBOOT EEPROM recovery card for {model.upper()} / BCM{soc} only.\n"
        "Use only on an ordinary non-secure-boot board with compatible firmware.\n"
        "Power off, insert this temporary card, power on and wait for green\n"
        "HDMI / rapid green ACT LED. Do not interrupt power during the update.\n"
        "On success power off and remove the card. Reboot without it.\n"
        "On failure remove the card after powering off and use official recovery.\n"
        "This is not an OS card; it contains no endpoint settings.\n"
        "ORIGCONF.TXT is the supplied base image config, NOT a live device backup.\n"
        f"Original image SHA256: {digest(original)}\n"
        f"New image SHA256: {new_sha}\n"
        f"BOOT_ORDER={order}\nTFTP_FILE_TIMEOUT={timeout}\nNET_BOOT_MAX_RETRIES={retries}\n",
        encoding="utf-8",
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tool", type=Path, required=True)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--model", choices=MODELS, required=True)
    parser.add_argument("--order", choices=sorted(ORDERS), required=True)
    parser.add_argument("--timeout", type=int, required=True)
    parser.add_argument("--retries", type=int, required=True)
    args = parser.parse_args()
    try:
        prepare(args.tool, args.source, args.output, args.model, args.order, args.timeout, args.retries)
    except (OSError, ValueError, subprocess.SubprocessError) as exc:
        print(f"EEPROM recovery preparation failed: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
