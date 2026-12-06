# titan-airdrop

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

One AirDrop session on the Titan Pocket, for titan-share (or a shell).

  titan-airdrop send [-n NAME] [-M MODEL] FILE...      find receivers, send FILE(s) to one
  titan-airdrop receive [-n NAME] [-M MODEL] [-m MIN]  be a receiver for MIN minutes (10)

NAME is what Apple devices show; MODEL the device model announced with it (OpenDrop's
SenderModelName/ReceiverModelName, "OpenDrop" by default; TITAN_AIRDROP_MODEL also sets it).
AirDrop has no picture of its own: an iPhone shows a contact's photo only when the sender's
Apple-signed record matches a contact, which we can't produce.

It brings up AWDL with titan-awdl (which sets up the driver's monitor interface and runs
`titan-airdrop owl`, AWDL itself: awdl/, ported from OWL; Wi-Fi leaves the access point while
it runs and is put back after), and speaks AirDrop on awdl0 itself
(opendrop/: OpenDrop's protocol, ported from its Python). Sending also puts up the AirDrop
BLE advertisement (btmgmt), which wakes iPhones in "Everyone" mode.

Events go to stdout, one JSON object a line, `{"event": ...}`:
  status {text}            what it is doing, in words for the user
  ready                    AWDL is up (send: looking for receivers; receive: visible)
  ble {on}                 the wake-up advertisement is (not) on
  searching                send: a search started (again after each send)
  receiver {id, name}      a receiver answered (send)
  asking {id, file}        waiting for the receiver to accept
  uploading {file}         it accepted, the file is going
  sent {file}              done
  declined {file}          the receiver said no
  failed {file?, text}     something went wrong
  done {id}                send: that receiver's files are through (sent or not)
  until {epoch}            receive: when it stops by itself
  receiving                receive: a sender's upload started
  received {path, bytes}   receive: a file arrived and was put away
  finished                 everything torn down (Wi-Fi back as it was)
and it reads commands from stdin, a line each: `send ID` (send the files to that receiver;
the search goes on after), `stop`. The end of stdin, SIGTERM, SIGINT or SIGHUP stop it too.

Received files go to ~/Documents/Received (the SD card's Documents folder; Photos shows
the photos there too). Nothing about receivers (names, addresses) is written anywhere by
this program.

TITAN_AIRDROP_MOCK=1 fakes the radio side (two receivers, an accepting send, a received
file from TITAN_AIRDROP_MOCK_FILE) for testing the UI without Wi-Fi going away.

| | |
|---|---|
| Programs | `titan-airdrop` |
| Library | no |
| License | GPL-3.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
From the project root:  userspace/titan-airdrop/build.sh  -> out/titan-airdrop
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
