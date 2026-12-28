import hashlib
import json
import os
import pathlib
import sqlite3
import subprocess
import sys


def key(text):
    return {"kind": 1, "text": text}


def submit(text):
    return {"kind": 3, "text": text}


def action(text):
    return {"kind": 4, "text": text}


def edit(field, value):
    count = len(value.encode())
    return {
        "kind": 7,
        "text": json.dumps({"field": field, "value": value, "start": count, "end": count}),
    }


def exercise(name, events, writes=False, accounts=False, mailto=None, session_settings=False):
    script = folder / f"{name}.script.json"
    script.write_text(json.dumps(events), encoding="utf-8")
    tree = folder / f"{name}.tree.json"
    extra = ["--fixture-writes"] if writes else []
    if accounts:
        extra.append("--fixture-accounts")
    if mailto is not None:
        extra.extend(["--mailto", mailto])
    environment = os.environ.copy()
    if session_settings:
        environment.pop("RUNE_MAIL_SETTINGS", None)
    subprocess.run(
        [exe, "--fixture", db, "--tree", tree, "--script", script, *extra],
        check=True,
        timeout=20,
        env=environment,
    )
    completed.append(name)
    return json.loads(tree.read_text(encoding="utf-8"))


exe, filename, scratch = sys.argv[1:]
db = pathlib.Path(filename)
folder = pathlib.Path(scratch)
completed = []

long_jump = exercise("long-jump", [key("G")])
assert long_jump["position"] == "511/511"
assert long_jump["rows"][long_jump["selection"]]["id"] == "fixture-510"
assert long_jump["rows"][0]["initials"] == "AL"
assert long_jump["rows"][1]["initials"] == "GH"
assert long_jump["rows"][0]["section"]
assert long_jump["rows"][0]["date"]

assert exercise("help", [key("?")])["overlay"] == "Keyboard Shortcuts"
assert exercise("help-toggle", [key("?"), key("?")])["overlay"] == ""

last = exercise("last-reader", [key("G"), key("l")])
assert last["pane"] == "reader"
assert "A sample message for Fixture thread 510." in last["document"]

reader = exercise("reader", [key("l")])
assert reader["pane"] == "reader"
assert "Testing the Bloodmail demo." in reader["document"]
assert "shadowrootmode" in reader["document"]
assert "Content-Security-Policy" in reader["document"]
assert "<script" not in reader["document"]

found = exercise("search", [key("/"), submit("subject:Welcome")])
assert len(found["rows"]) == 1
assert found["rows"][0]["id"] == "welcome"
unread = exercise("search-unread", [key("/"), submit("is:unread")])
assert [row["id"] for row in unread["rows"]] == ["welcome"]
recent = exercise("search-newest-first", [key("/"), submit("subject:Fixture")])
assert [row["id"] for row in recent["rows"]] == [f"fixture-{i}" for i in range(1, 201)]

exercise("save-search", [key("/"), submit("subject:Welcome"), action("save_search"), submit("Welcome")])
saved = exercise("run-saved", [action("saved_searches"), action("saved/0")])
assert saved["rows"][0]["id"] == "welcome"
assert len(saved["rows"]) == 1

settings_path = folder / "settings.toml"
appearance_preview = [
    action("preference/theme/dark"),
    action("preference/accent/jade"),
    action("preference/density/compact"),
    action("preference/initials/false"),
]
before_settings = exercise("settings-baseline", [key("G")])
preview = exercise("settings-preview", [key("G"), key("<D-,>"), *appearance_preview])
assert preview["overlay"] == "Settings" and preview["settings"]["focus"] == 3
assert preview["dark"] and preview["compact"] and preview["accent"] == "jade"
assert preview["settings"]["initials"] is False
assert preview["settings"]["can_save"] and not preview["settings"]["error"]
assert preview["selection"] == before_settings["selection"]
assert not settings_path.exists()

cancelled = exercise("settings-cancel", [key("G"), action("settings"), *appearance_preview, key("<Esc>")])
assert cancelled["overlay"] == "" and cancelled["settings"] is None
assert cancelled["restore_list_offset"]
for field in ("dark", "compact", "accent", "selection", "position"):
    assert cancelled[field] == before_settings[field]
assert not settings_path.exists()

saved_settings = exercise("preferences", [action("settings"), *appearance_preview, action("settings/save")])
assert saved_settings["overlay"] == "" and saved_settings["dark"] and saved_settings["compact"]
saved_source = settings_path.read_text(encoding="utf-8")
assert 'theme = "dark"' in saved_source and 'density = "compact"' in saved_source
assert 'accent = "jade"' in saved_source and "initials = false" in saved_source

appearance = exercise("settings-appearance-tab", [action("settings"), key("]"), key("[")])["settings"]
assert appearance["focus"] == 0 and appearance["theme"] == "dark"
assert appearance["density"] == "compact" and appearance["initials"] is False

mail_options = exercise("settings-mail-tab", [
    action("settings"), key("]"), key("<Space>"), key("<Tab>"),
    key("2"), key("5"), key("9"), key("<Right>"), key("<Tab>"),
    key("9"), key("9"), key("9"), key("9"), key("<BS>"), key("<Left>"),
])["settings"]
assert mail_options["focus"] == 6 and mail_options["notifications"] is False
assert mail_options["send_delay"] == 260 and mail_options["days"] == 364
assert settings_path.read_text(encoding="utf-8") == saved_source

reset_mail = exercise("settings-reset-mail", [
    action("settings"), key("]"), action("preference/notifications/false"),
    action("preference/send_undo_seconds/0"), action("preference/cache_days/90"), key("r"),
])["settings"]
assert reset_mail["notifications"] and reset_mail["send_delay"] == 10 and reset_mail["days"] == 30
assert reset_mail["theme"] == "dark" and reset_mail["density"] == "compact"

reset_appearance = exercise("settings-reset-appearance", [
    action("settings"), action("preference/notifications/false"), key("["), action("settings/reset"),
])["settings"]
assert reset_appearance["focus"] == 0 and reset_appearance["theme"] == "system"
assert reset_appearance["density"] == "comfortable" and reset_appearance["initials"]
assert reset_appearance["notifications"] is False and reset_appearance["accent"] == "indigo"
assert settings_path.read_text(encoding="utf-8") == saved_source

invalid_source = "[invalid\n"
settings_path.write_text(invalid_source, encoding="utf-8")
failed_save = exercise("settings-save-error", [
    action("settings"), action("preference/theme/dark"), action("settings/save"),
])
assert failed_save["overlay"] == "Settings" and failed_save["settings"]["error"]
assert settings_path.read_text(encoding="utf-8") == invalid_source
settings_path.write_text(saved_source, encoding="utf-8")

session = exercise("settings-apply-for-session", [
    action("settings"), action("preference/theme/dark"), action("settings/save"), action("settings"),
], session_settings=True)
assert session["overlay"] == "Settings" and session["settings"]["theme"] == "dark"
assert not session["settings"]["can_save"]
assert settings_path.read_text(encoding="utf-8") == saved_source

snooze = exercise("snooze", [key("B"), key("1"), action("go_snoozed")])
assert len(snooze["rows"]) == 1 and snooze["rows"][0]["id"] == "welcome"
assert exercise("snooze-keyboard-view", [key("B"), key("k"), key("<CR>")])["title"] == "Snoozed"
wake = exercise("unsnooze", [action("go_snoozed"), action("snooze"), action("snooze/remove"), action("go_inbox")])
assert len(wake["rows"]) == 511

with sqlite3.connect(db) as original, sqlite3.connect(folder / "before-archive.db") as snapshot:
    original.backup(snapshot)
archived = exercise(
    "archive-snoozed",
    [action("snooze"), action("snooze/hour"), action("go_all_mail"), key("a"), action("go_snoozed")],
    writes=True,
)
assert not archived["rows"]
with sqlite3.connect(db) as original, sqlite3.connect(folder / "before-archive.db") as snapshot:
    snapshot.backup(original)
exercise("unsnooze-restored", [action("go_snoozed"), action("snooze"), action("snooze/remove")])

offline = exercise("offline-archive", [key("a")])
assert len(offline["rows"]) == 511 and offline["notice"] == "Actions unavailable offline"

star = exercise("star", [key("s"), action("go_starred")], writes=True)
assert len(star["rows"]) == 1 and star["rows"][0]["id"] == "welcome"
unstar = exercise("unstar", [key("s"), action("go_starred")], writes=True)
assert not unstar["rows"]

archive = exercise("archive-and-undo", [key("V"), key("j"), key("a"), key("u")], writes=True)
assert len(archive["rows"]) == 511

body = "αβγ " + "A long test line. " * 800
draft = exercise(
    "draft",
    [key("c"), edit("To", "fixture@example.invalid"), edit("Subject", "Draft fixture"), edit("Body", body), key("<D-s>"), action("go_drafts")],
    writes=True,
)
assert draft["pane"] == "mailbox" and draft["title"] == "Drafts"
assert len(draft["rows"]) == 1 and draft["rows"][0]["subject"] == "Draft fixture"

reopened = exercise("reopen-draft", [action("go_drafts"), key("l")])
assert reopened["pane"] == "composer"
assert reopened["form"]["body"] == body

reply = exercise("reply-from-list", [action("reply")])
assert reply["pane"] == "composer"
assert reply["form"]["subject"] == "Re: Welcome to Bloodmail"
assert "Testing the Bloodmail demo." in reply["form"]["body"]

hold = exercise("send-and-undo", [action("go_drafts"), key("l"), key("<D-CR>"), action("undo")], writes=True)
assert hold["pane"] == "composer"
with sqlite3.connect(db) as connection:
    assert connection.execute("SELECT COUNT(*) FROM drafts WHERE state = 'send'").fetchone()[0] == 0

# Test HTML rendering and MIME forwarding with a second, locally cached message.
raw = b"""From: Grace Hopper <grace@example.invalid>
To: fixture@example.invalid
Subject: Fixture thread 1
MIME-Version: 1.0
Content-Type: multipart/mixed; boundary=example

--example
Content-Type: text/html; charset=utf-8

<a href="https://example.invalid/">Inspect</a><script>hidden</script>
--example
Content-Type: text/plain
Content-Disposition: attachment; filename="sample.txt"

Example attachment
--example--
""".replace(b"\n", b"\r\n")
with sqlite3.connect(db) as connection:
    connection.execute(
        "UPDATE bodies SET raw=?, html_unsanitized=?, attachment_names=? WHERE message_id='message-fixture-1'",
        (raw, '<a href="https://example.invalid/">Inspect</a><script>hidden</script>', "sample.txt"),
    )

html = exercise("html-and-links", [key("j"), key("l"), action("link_hints")])
assert "Inspect" in html["document"] and "<script" not in html["document"]
assert html["overlay"] == "Links" and html["mode"] == "HINT"
assert any(control["action"] == "open_link/rm-link:0" for control in html["controls"])

files = exercise("attachments", [key("j"), key("l"), action("attachments")])
assert any(control["title"] == "sample.txt" for control in files["controls"])
forward = exercise("forward", [key("j"), action("forward")])
assert forward["form"]["attachments"] == ["sample.txt"]

labels = exercise("labels-keyboard", [key("g"), key("l"), key("<Down>"), key("<CR>")])
assert labels["title"] == "Inbox" and labels["overlay"] == ""

signature = "Regards,\nAndré"
staged_signature = exercise("settings-signature-tab", [
    action("settings"), key("<S-Tab>"), submit(signature),
    action("settings/focus/4"), key("s"),
])
assert staged_signature["overlay"] == "Settings"
assert staged_signature["settings"]["focus"] == 8
assert staged_signature["settings"]["owner"] == "fixture@example.invalid"
assert staged_signature["settings"]["signature"] == signature
assert settings_path.read_text(encoding="utf-8") == saved_source

cancel_signature = exercise("signature-cancel", [action("settings"), key("s"), submit(signature), key("<Esc>")])
assert cancel_signature["overlay"] == "" and settings_path.read_text(encoding="utf-8") == saved_source

saved_signature = exercise("signature-save", [action("settings"), key("s"), submit(signature), key("<D-CR>")])
assert saved_signature["overlay"] == ""
new = exercise("signature-new", [key("c")])
assert new["form"]["body"] == "\n\n-- \n" + signature
linked = exercise("mailto", [], mailto="mailto:a+tag@example.invalid?subject=Review&body=Note")
assert linked["form"]["to"] == "a+tag@example.invalid"
assert linked["form"]["subject"] == "Review"
assert linked["form"]["body"] == "Note\n\n-- \n" + signature
signed_reply = exercise("signature-reply", [action("reply")])
assert signed_reply["form"]["body"].index(signature) < signed_reply["form"]["body"].index("Testing the Bloodmail demo.")
assert exercise("signature-existing", [action("go_drafts"), key("l")])["form"]["body"] == body
exercise("signature-clear", [
    action("settings"), action("settings/focus/8"), action("settings/clear"), action("settings/save"),
])
assert exercise("signature-cleared", [key("c")])["form"]["body"] == ""

# Use an actual saved draft payload for both uncertain states.
with sqlite3.connect(db) as connection:
    connection.execute("UPDATE drafts SET state='send',attempt='send',due=NULL,send_id='42',send_at=0")
held = exercise("held-send", [action("go_drafts"), key("l")])
assert held["overlay"] == "Draft Recovery" and held["form"] is None
assert any("0000000000000000000000000000002a@rune-mail.local" in e["text"] for e in held["elements"])
exercise("held-read-only", [action("go_drafts"), key("l"), action("recovery/keep")])
with sqlite3.connect(db) as connection:
    assert connection.execute("SELECT attempt FROM drafts").fetchone()[0] == "send"
exercise("recover", [action("go_drafts"), key("l"), action("recovery/keep")], writes=True)
with sqlite3.connect(db) as connection:
    assert connection.execute("SELECT state, attempt, send_id, due FROM drafts").fetchone() == ("failed", None, None, None)
    connection.execute("UPDATE drafts SET attempt='create',due=NULL")
held = exercise("held-create", [action("go_drafts"), key("l")], writes=True)
assert any("Gmail Drafts" in e["text"] for e in held["elements"])
dismiss = exercise("dismiss", [action("go_drafts"), key("l"), action("recovery/dismiss")], writes=True)
assert not dismiss["rows"]

# The account catalog uses the hash of the normalized mailbox address.
second_owner = "other@example.invalid"
account_dir = pathlib.Path(str(db) + ".accounts")
account_dir.mkdir(mode=0o700)
second = account_dir / (hashlib.sha256(second_owner.encode()).hexdigest() + ".db")
with sqlite3.connect(db) as original, sqlite3.connect(second) as copy:
    original.backup(copy)
    copy.execute("UPDATE sync_state SET value=? WHERE key='account'", (second_owner,))
    copy.execute("UPDATE bodies SET text='Second mailbox message' WHERE message_id='m1'")
    copy.execute("UPDATE threads SET last_date=1780000000001 WHERE id='welcome'")
    copy.execute("UPDATE thread_labels SET last_date=1780000000001 WHERE thread_id='welcome'")
    copy.execute("UPDATE fts SET rowid=rowid+1024, recipients=?, body='Second mailbox message' WHERE rowid=(SELECT fts_key FROM messages WHERE id='m1')", (second_owner,))
    copy.execute("UPDATE messages SET internal_date=1780000000001, fts_key=fts_key+1024, to_addr=? WHERE id='m1'", (second_owner,))
second.chmod(0o600)
combined = exercise("combined", [], accounts=True)
assert len(combined["rows"]) == 1022
assert combined["rows"][0]["owner"] == second_owner
assert combined["rows"][1]["owner"] == "fixture@example.invalid"
assert combined["rows"][0]["id"] != combined["rows"][1]["id"]
reader = exercise("combined-reader", [key("l")], accounts=True)
assert reader["owner"] == second_owner and "Second mailbox message" in reader["document"]
reply = exercise("combined-reply", [action("reply")], accounts=True)
assert reply["owner"] == second_owner and "Second mailbox message" in reply["form"]["body"]
starred = exercise("combined-star", [key("s"), action("go_starred")], writes=True, accounts=True)
assert len(starred["rows"]) == 1 and starred["rows"][0]["owner"] == second_owner
undone = exercise("combined-undo", [key("s"), key("u"), action("go_starred")], writes=True, accounts=True)
assert len(undone["rows"]) == 1 and undone["rows"][0]["owner"] == second_owner
group = [key("V"), key("j"), key("a")]
grouped = exercise("combined-group", group + [key("u")], writes=True, accounts=True)
assert len(grouped["rows"]) == 1022
assert grouped["rows"][0]["owner"] == second_owner and grouped["rows"][1]["owner"] == "fixture@example.invalid"
snoozed = exercise("combined-snooze", [action("snooze"), action("snooze/hour"), action("go_snoozed")], writes=True, accounts=True)
assert len(snoozed["rows"]) == 1 and snoozed["rows"][0]["owner"] == second_owner
inbox = exercise("combined-inbox", [], accounts=True)
assert len(inbox["rows"]) == 1021 and inbox["rows"][0]["owner"] == "fixture@example.invalid"

unavailable = exercise("settings-unified-signature", [
    action("settings"), key("s"), submit("Unavailable signature"),
], accounts=True)["settings"]
assert unavailable["focus"] == 8 and unavailable["owner"] == "" and unavailable["signature"] == ""

exercise("settings-controls", [
    action("settings"), action("preference/cache_days/90"), action("preference/send_undo_seconds/0"),
    key("<CR>"), action("preference/preset/gmail"),
])
settings_text = settings_path.read_text(encoding="utf-8")
assert "cache_days = 90" in settings_text
assert "send_undo_seconds = 0" in settings_text
assert 'preset = "gmail"' in (folder / "keys.toml").read_text()

assert settings_text.count("[signatures]") == 1
(folder / "settings.toml").write_text(settings_text.replace(
    "[signatures]", '[signatures]\n"other@example.invalid" = "Second signature"', 1
))
link = "mailto:a+tag@example.invalid?subject=Review&body=Note"
chooser = exercise("combined-mailto-choose", [], accounts=True, mailto=link)
assert chooser["overlay"] == "Accounts" and chooser["form"] is None
chosen = exercise("combined-mailto-sender", [action("account/1")], accounts=True, mailto=link)
assert chosen["owner"] == second_owner and chosen["form"]["to"] == "a+tag@example.invalid"
assert chosen["form"]["body"] == "Note\n\n-- \nSecond signature"
assert chosen["form"]["subject"] == "Review"
print(f"{len(completed)} windowless fixture scripts passed.")
