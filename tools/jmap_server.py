#!/usr/bin/env python3
"""A real JMAP server on this machine for tests: Stalwart in Docker, with test accounts and mail.

    python3 tools/jmap_server.py up       # a fresh server: accounts and fixture mail, then the env
    python3 tools/jmap_server.py env      # the environment the JMAP tests read
    python3 tools/jmap_server.py down     # stop it (the server keeps nothing: each `up` is new)

`up` prints the environment for the crate's real-server tests:

    eval "$(python3 tools/jmap_server.py up)"
    python3 tools/hb.py test hyperbox-jmap stalwart

Without HYPERBOX_JMAP_SERVER those tests do nothing. The same server also speaks IMAP and SMTP
on the printed ports, so one mailbox can be read both ways.

The server listens on 127.0.0.1 only, over plain HTTP: the tests send their requests there
(`Jmap::routed`), while the session's URLs name JMAP_HOST, as a real server's would. Every
address is example.com and every password a test value.
"""

import base64
import json
import os
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from email.message import EmailMessage
from email.utils import format_datetime
from datetime import datetime, timedelta, timezone

IMAGE = "stalwartlabs/stalwart:v1.3.1"
CONTAINER = "hyperbox-jmap"
JMAP_HOST = "jmap.example.com"
PORTS = {"http": (18080, 8080), "imap": (11143, 143), "smtp": (11587, 587)}
ORIGIN = f"http://127.0.0.1:{PORTS['http'][0]}"
ADMIN = ("admin", "hyperbox-test-admin")
DOMAIN = "example.com"
# The accounts: `ada` holds the fixture mail, `bob` starts empty.
ACCOUNTS = {"ada": "hyperbox-test-ada", "bob": "hyperbox-test-bob"}
# Ada's own folder, beside the server's Inbox, Sent, Drafts, Trash and Junk.
FOLDER = "Travel"
# Ada's fixture mail: (folder, subject, from), newest first. A test counts on it.
MAIL = [
    ("Inbox", "Lunch on Friday", "grace@example.com"),
    ("Inbox", "The quarterly report", "linus@example.com"),
    ("Inbox", "Photos from the trip", "grace@example.com"),
    (FOLDER, "Your flight is confirmed", "tickets@example.com"),
    ("Inbox", "Welcome to the team", "linus@example.com"),
]
CORE = "urn:ietf:params:jmap:core"
MAILCAP = "urn:ietf:params:jmap:mail"


def docker(*args, check=True, capture=True):
    return subprocess.run(["docker", *args], check=check, text=True, capture_output=capture)


def call(auth, calls, using=(CORE, MAILCAP)):
    """The method responses of one JMAP request; a method error stops the tool."""
    body = json.dumps({"using": list(using), "methodCalls": calls}).encode()
    answer = json.loads(request("POST", "/jmap/", auth, body, "application/json"))
    for name, args, _ in answer["methodResponses"]:
        if name == "error" or args.get("notCreated") or args.get("notUpdated"):
            sys.exit(f"jmap_server: {name} failed: {json.dumps(args)}")
    return answer["methodResponses"]


def request(method, path, auth, body=None, kind=None):
    token = base64.b64encode(f"{auth[0]}:{auth[1]}".encode()).decode()
    req = urllib.request.Request(ORIGIN + path, data=body, method=method)
    req.add_header("Authorization", f"Basic {token}")
    if kind:
        req.add_header("Content-Type", kind)
    with urllib.request.urlopen(req, timeout=10) as answer:
        return answer.read()


def wait_ready():
    for _ in range(120):
        try:
            request("GET", "/jmap/session", ADMIN)
            return
        except (urllib.error.URLError, ConnectionError):
            time.sleep(0.25)
    logs = docker("logs", CONTAINER, check=False).stderr
    sys.exit(f"jmap_server: Stalwart did not answer in 30 s\n{logs[-2000:]}")


def start():
    docker("rm", "-f", CONTAINER, check=False)
    ports = [a for host, inner in PORTS.values() for a in ("-p", f"127.0.0.1:{host}:{inner}")]
    docker(
        "create", "--name", CONTAINER, "--hostname", JMAP_HOST, *ports,
        "-e", f"STALWART_RECOVERY_ADMIN={ADMIN[0]}:{ADMIN[1]}", IMAGE,
    )
    # A config file skips the setup wizard: it names only the data store.
    with tempfile.TemporaryDirectory() as tmp:
        config = os.path.join(tmp, "config.json")
        with open(config, "w") as f:
            json.dump({"@type": "RocksDb", "path": "/var/lib/stalwart/"}, f)
        docker("cp", config, f"{CONTAINER}:/etc/stalwart/config.json")
    docker("start", CONTAINER)
    wait_ready()


def provision():
    admin = (CORE, "urn:stalwart:jmap")
    created = call(ADMIN, [["x:Domain/set", {"create": {"d": {"name": DOMAIN}}}, "0"]], admin)
    domain = created[0][1]["created"]["d"]["id"]
    users = {
        name: {
            "@type": "User",
            "name": name,
            "domainId": domain,
            "credentials": {"0": {"@type": "Password", "secret": secret}},
        }
        for name, secret in ACCOUNTS.items()
    }
    call(ADMIN, [["x:Account/set", {"create": users}, "0"]], admin)


def seed():
    ada = (f"ada@{DOMAIN}", ACCOUNTS["ada"])
    session = json.loads(request("GET", "/jmap/session", ada))
    account = session["primaryAccounts"][MAILCAP]
    got = call(ada, [["Mailbox/get", {"accountId": account, "properties": ["name", "role"]}, "0"]])
    boxes = {m["name"]: m["id"] for m in got[0][1]["list"]}
    if FOLDER not in boxes:
        made = call(ada, [["Mailbox/set", {"accountId": account, "create": {"f": {"name": FOLDER}}}, "0"]])
        boxes[FOLDER] = made[0][1]["created"]["f"]["id"]
    now = datetime.now(timezone.utc).replace(microsecond=0)
    imports = {}
    for i, (folder, subject, sender) in enumerate(MAIL):
        sent = now - timedelta(hours=i + 1)
        message = EmailMessage()
        message["From"] = sender
        message["To"] = f"ada@{DOMAIN}"
        message["Subject"] = subject
        message["Date"] = format_datetime(sent)
        message["Message-ID"] = f"<fixture-{i}@{DOMAIN}>"
        message.set_content(f"{subject}.\n\nA test message for Hyperbox's JMAP tests.\n")
        upload = request("POST", f"/jmap/upload/{account}/", ada, message.as_bytes(), "message/rfc822")
        imports[f"m{i}"] = {
            "blobId": json.loads(upload)["blobId"],
            "mailboxIds": {boxes[folder]: True},
            "keywords": {"$seen": True} if i >= 2 else {},
            "receivedAt": sent.strftime("%Y-%m-%dT%H:%M:%SZ"),
        }
    call(ada, [["Email/import", {"accountId": account, "emails": imports}, "0"]])


def env():
    lines = {
        "HYPERBOX_JMAP_SERVER": ORIGIN,
        "HYPERBOX_JMAP_SESSION": f"https://{JMAP_HOST}/jmap/session",
        "HYPERBOX_JMAP_USER": f"ada@{DOMAIN}",
        "HYPERBOX_JMAP_PASSWORD": ACCOUNTS["ada"],
        "HYPERBOX_JMAP_USER2": f"bob@{DOMAIN}",
        "HYPERBOX_JMAP_PASSWORD2": ACCOUNTS["bob"],
        "HYPERBOX_JMAP_IMAP_PORT": str(PORTS["imap"][0]),
        "HYPERBOX_JMAP_SMTP_PORT": str(PORTS["smtp"][0]),
    }
    for key, value in lines.items():
        print(f"export {key}={value}")


def main():
    command = sys.argv[1] if len(sys.argv) > 1 else "up"
    if command == "up":
        start()
        provision()
        seed()
        env()
    elif command == "env":
        env()
    elif command == "down":
        docker("rm", "-f", CONTAINER, check=False)
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main()
