# Going on with a broken transfer

**Switched off.** The code is in, but nobody can turn it on: `RESUME_PROVEN` in `client/src-tauri/src/transfer/resume.rs` is `false` until resuming has a formal model in `formal/`, like the rest, and every property of it is proved, with a code that leaks later and with a hostile server too. There is none yet. Until then Relay keeps nothing. The window has no setting for it yet either.

What it does once both sides switch it on:

- **When the connection breaks**, the receiver keeps what arrived in a hidden folder named `.relay-unfinished`, inside the folder it saves to. Each transfer has a folder of its own there, with a record and the unfinished parts.
- **To go on**, the sender sends the same files again and the receiver enters the new code, with the same folder. Files that are finished are not sent again. The keys are new for every try.
- **Both computers check** what is there with SHA-256 before anything goes on. A part that does not match starts again. Before a file gets its real name, the whole file is read from the disk once more and compared with the sender's checksum.
- **A finished file is never replaced.** If it changed on either side, the transfer stops and says so.
- **It is deleted** by Cancel, by finishing, or by the next receive into that folder once it is older than seven days. With it off nothing is deleted: remove `.relay-unfinished` yourself.
- **The sender learns** which part the receiver has and its SHA-256, after the receiver accepted. Somebody who has the code can use that to confirm a guess about the contents.
- **Relay 3.0.0** cannot go on. A transfer from it neither uses nor deletes what is kept, except what is older than seven days.
- **After a restart** Relay knows a kept part by its name only. A file that a cloud program put there under that name counts as the kept one, and is deleted as such.
- **Windows** keeps nothing, because files cannot be told apart there as this needs. Neither does a disk without second names for a file, like a USB stick with exFAT or FAT.
