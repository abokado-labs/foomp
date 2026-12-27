# Security

Please report a security problem privately: on Foomp's GitHub page, choose
**Security**, then **Report a vulnerability**. Do not open a public issue.
You will get an answer as soon as possible; this is a free project that people
work on in their own time.

Only the latest release gets fixes.

## What Foomp protects, and what it does not

- Transfers are encrypted. Each device has its own key, made on first start.
- Nothing is saved until you accept, except from devices you chose to always
  accept from. Those are recognised by their key, not by their name.
- Names of received files are cleaned, so a file cannot be written outside the
  folder you chose, and no existing file is replaced.
- Anyone on your network can see the name you gave your computer and can ask to
  send you something. They can also call their device what they like: accept
  only what you expect. A PIN in Settings keeps strangers from asking.
- Files shared with a phone by QR code can only be fetched with the secret in
  that code, and only until you close the window. Until then, a phone that used
  the code is recognised by its network address, so another device that takes
  over that address could fetch the files, too. The phone's browser cannot check
  that it is talking to your computer, which is why it warns. For anything
  confidential, use the app on both sides.
