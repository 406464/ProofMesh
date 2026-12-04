"""Run the official Goldbach CLI with a certificate already checked by ProofMesh."""

import runpy
import shutil
import sys
from pathlib import Path


def main():
    artifact, source_digest, certificate_digest, *args = sys.argv[1:]
    script = Path("tools/goldbach.py")
    sys.argv = [str(script), *args]
    cli = runpy.run_path(str(script))["main"]
    official = cli.__globals__
    desk = official["desk"]

    def export_certificate(repo_root, gap, kind, out_path):
        if kind != "prove":
            raise SystemExit("KProof delivery requires an official proof lease")
        shutil.copyfile(artifact, out_path)
        return True, None

    def require_certificate(operation, body, *args, **kwargs):
        if operation == "submit" and (body.get("source_sha256") != source_digest
                                      or body.get("kproof_sha256") != certificate_digest):
            raise SystemExit("Official submission is missing its matching source or KProof")
        return desk(operation, body, *args, **kwargs)

    if not callable(official.get("try_export_local_kproof")):
        raise SystemExit("This official CLI version cannot use the ProofMesh certificate adapter")
    official["try_export_local_kproof"] = export_certificate
    official["desk"] = require_certificate
    cli()


if __name__ == "__main__":
    main()
