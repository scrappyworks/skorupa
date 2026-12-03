# Linux-PAM adapter

`lock/src/pam/native.rs` maps the transaction policy in `lock/src/pam/` onto
[`scrappyworks/rust-pam-client`](https://github.com/scrappyworks/rust-pam-client),
a fork of `pam-client2` 0.5.6 pinned by revision in `lock/Cargo.toml`. The
fork holds all FFI; Skorupa adds no `unsafe`.

## Why a fork

`pam-client2` 0.5.6 (upstream `804ced7`) is a maintained fork of `pam-client`,
whose `ConversationHandler` the COSMIC locker uses for the same
`pam_authenticate` then `pam_acct_mgmt` sequence. Swaylock calls only
`pam_authenticate`; niri leaves authentication to its lock client. As released,
0.5.6 fails #117-#119:

| Gap in 0.5.6 | Fork commit |
| --- | --- |
| Replies freed without wiping when a later message in the batch fails; the handler's `CString` dropped unwiped; a failed `strdup` sent as an empty reply | `b65d2f0` |
| Errors inside `pam_converse` that the handler never sees (unsupported style, allocation) | `3bd8444` (`conversation_failed`) |
| `pam_end` status only discarded in `Drop` | `cb88b6a` (`Context::end`) |
| `PAM_USER` only through lossy UTF-8 | `5fc6c00` (`Context::user_bytes`) |
| `bitflags/serde` always on, against REQ-DEP-004 | `3f25a26` |
| Teardown frees whatever `PAM_CONV` points to, which a module may replace; `pam_end` gets `PAM_SUCCESS` after a lookup; a failed `pam_start` leaks the handler | `5f1fb03` |
| Invalid `pam_converse` arguments bypass `conversation_failed` | `d0c53fb` |
| Binary replies and the size table panic on allocation failure | `913fe61` |
| No way to read stacks from a directory without the system `other` | `f8b05f1` (`Context::new_in_confdir`) |
| Empty `confdir` or a path-valued service escapes the directory; partial replies wiped only after the failure callback | `f70e1df`, `a6ce16d` |
| A null entry in the message array became a reference (crash instead of `CONV_ERR`, REQ-AUTH-003) | `26103d9`, `0846a6e`, `6825c34` |

The fork needs Linux-PAM 1.4 or later (`pam_start_confdir`).

## Ownership under `pam_conv(3)`

The handler copies the password once into an exactly sized `CString`. The fork
duplicates it into `malloc` memory and wipes the `CString`. If the batch fails,
the fork wipes and frees every reply before returning; only on `PAM_SUCCESS`
does the calling module own the replies. Wiping them is then the module's job:
Linux-PAM 1.7 `pam_get_authtok` wipes the reply and `pam_end` wipes the stored
token. Nothing here holds for other modules or a killed process.

## Service and user

`pwcheck` reads stacks only from `/etc/skorupa/pam.d` (`pam_start_confdir`),
which must not contain `other`. Linux-PAM picks a fallback per management
group, so with `/etc/pam.d` a stack without `account` lines would run the
`other` account policy (#140); here `pam_acct_mgmt` fails instead. The
service name must be `[a-z0-9-]{1,64}`, not `other`, and present in that
directory. The NixOS module installs an explicit `pam_unix` stack there.
The user must be valid UTF-8, which keeps the `PAM_USER` comparison
exact. Authentication and account checks pass `PAM_SILENT` and
`PAM_DISALLOW_NULL_AUTHTOK`. Policy codes (`AUTH_ERR`, `PERM_DENIED`,
`USER_UNKNOWN`, `MAXTRIES`, `ACCT_EXPIRED`, `NEW_AUTHTOK_REQD`,
`AUTHTOK_EXPIRED`) are denials; every other code is `Unavailable`.

## Reference lockers

Sequences read from upstream sources on 2026-12-02; differences are
deliberate, not gaps.

| Locker | Calls | Flags | User check | `pam_end` status |
| --- | --- | --- | --- | --- |
| Swaylock (`pam.c`) | `pam_authenticate` until success, `pam_setcred(PAM_REFRESH_CRED)` | 0 | none | checked |
| Hyprlock (`src/auth/Pam.cpp`) | `pam_authenticate`, sets `PAM_FAIL_DELAY` | 0 | none | ignored |
| COSMIC (`cosmic-greeter` `src/locker.rs`, `pam-client`) | `pam_authenticate`, `pam_acct_mgmt` | `NONE` | none | dropped |
| Skorupa `pwcheck` | `pam_authenticate`, `PAM_USER`, `pam_acct_mgmt`, `PAM_USER`, `pam_end` | `SILENT \| DISALLOW_NULL_AUTHTOK` | exact bytes, twice | checked |

- Swaylock and Hyprlock skip `pam_acct_mgmt`, so an expired or locked
  account with a valid password unlocks them; REQ-AUTH-005 forbids that.
- No `pam_setcred`: `pwcheck` is a separate root process that exits at once,
  so refreshed credentials would land in the wrong process (REQ-AUTH-006).
  Kerberos ticket refresh on unlock is out of scope.
- `PAM_SILENT` drops module messages that the lock UI could not show anyway;
  the conversation still accepts them. The module's fail delay is kept as a
  brake on guessing.
- One attempt per process: retries are new connections, as `vm-pwcheck-socket`
  checks.
