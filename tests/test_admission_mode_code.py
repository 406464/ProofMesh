import threading
from contextlib import closing
from urllib.error import HTTPError
from urllib.request import Request, urlopen

from proofmesh.db import ProofMeshDB
from proofmesh.server import ProofMeshHTTPServer
from proofmesh.service import ProofMeshService
from proofmesh.verifier import Verifier


def test_admission_mode_required_same_code_get_post(tmp_path):
    # #241: with remote verifier mode disabled, GET and POST on the same URL
    # must return the same status code. Previously GET returned 404 while POST
    # returned 400 for the identical "remote verifier mode required" message.
    with closing(ProofMeshDB(tmp_path / "adm.db")) as db:
        service = ProofMeshService(db, Verifier("mock"))
        tokens = {"vt": {"role": "verifier", "member_id": "v1"}}
        with ProofMeshHTTPServer(("127.0.0.1", 0), service, tokens=tokens) as server:
            thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.02})
            thread.start()
            base = f"http://127.0.0.1:{server.server_port}"

            def code(method):
                req = Request(base + "/api/verifiers/admission", method=method,
                              headers={"Authorization": "Bearer vt"})
                try:
                    with urlopen(req, timeout=3) as reply:
                        return reply.status
                except HTTPError as exc:
                    return exc.code

            try:
                assert code("GET") == code("POST") == 400
            finally:
                server.shutdown()
                thread.join(timeout=3)