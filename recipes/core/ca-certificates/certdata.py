#!/usr/bin/env python3
"""Convert Mozilla's certdata.txt to a PEM bundle of the CAs trusted for HTTPS.

Usage: certdata.py certdata.txt YYYY-MM-DD > ca-certificates.crt

A PEM bundle cannot say that a CA is only trusted for certificates issued before a
date. As in curl's mk-ca-bundle, such a CA is left out once the date has passed, because
its new certificates must not be accepted. The given date counts as today, so that a
rebuild gives the same file.
"""

import base64
import re
import sys
import textwrap


def parse(path):
    """Yield each object as a dictionary of attributes. Octal values become bytes."""
    item, value = {}, None
    with open(path, encoding="utf-8") as file:
        for line in file:
            line = line.strip()
            if value is not None:
                if line == "END":
                    value = None
                else:
                    value += bytes(int(code, 8) for code in line.split("\\")[1:])
            elif not line or line.startswith("#") or line == "BEGINDATA":
                continue
            else:
                name, kind, *rest = line.split(None, 2)
                if name == "CKA_CLASS" and item:
                    yield item
                    item = {}
                if kind == "MULTILINE_OCTAL":
                    item[name] = value = bytearray()
                else:
                    item[name] = rest[0] if rest else ""
    yield item


def main():
    objects = list(parse(sys.argv[1]))
    today = sys.argv[2].replace("-", "")[2:].encode()
    key = lambda item: (bytes(item["CKA_ISSUER"]), bytes(item["CKA_SERIAL_NUMBER"]))
    trusted = {
        key(item)
        for item in objects
        if item["CKA_CLASS"] == "CKO_NSS_TRUST"
        and item["CKA_TRUST_SERVER_AUTH"] == "CKT_NSS_TRUSTED_DELEGATOR"
    }
    count = 0
    for item in objects:
        if item["CKA_CLASS"] != "CKO_CERTIFICATE" or key(item) not in trusted:
            continue
        label = item["CKA_LABEL"].strip('"')
        distrust = item.get("CKA_NSS_SERVER_DISTRUST_AFTER", "CK_FALSE")
        if distrust != "CK_FALSE":
            if not re.fullmatch(rb"\d{12}Z", distrust):
                sys.exit(f"error: unknown date format for {label}: {bytes(distrust)}")
            if distrust[:6] < today:
                print(f"left out, distrusted after {distrust.decode()}: {label}", file=sys.stderr)
                continue
        encoded = "\n".join(textwrap.wrap(base64.b64encode(item["CKA_VALUE"]).decode(), 64))
        print(f"# {label}\n-----BEGIN CERTIFICATE-----\n{encoded}\n-----END CERTIFICATE-----\n")
        count += 1
    if count < 50:
        sys.exit(f"error: only {count} certificates, the format may have changed")
    print(f"{count} certificates", file=sys.stderr)


if __name__ == "__main__":
    main()
