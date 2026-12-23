# Demo GIF for the README.
#
# Regenerate with `vhs assets/demo.tape` from the repository root, against a
# disposable TrueNAS with a pool named tank and no tank/demo dataset. Export
# TRUENAS_BASE_URL, TRUENAS_USERNAME, TRUENAS_API_KEY_FILE and
# TRUENAS_TLS_FINGERPRINT in the calling shell. The tape creates tank/demo and
# deletes it again.

Output assets/demo.gif

Require truenas

Set Shell "bash"
Set FontSize 16
Set Width 1460
Set Height 400
Set Padding 24
Set TypingSpeed 40ms
Set Theme "Catppuccin Mocha"

Hide
Type "export PS1='$ ' && clear"
Enter
Show

Type "truenas status"
Sleep 500ms
Enter
Sleep 3s

Type "truenas pool list"
Sleep 500ms
Enter
Sleep 3s

Hide
Type "clear"
Enter
Show

Type "truenas dataset create tank/demo --comments 'Created from the terminal'"
Sleep 500ms
Enter
Sleep 4s

Type "truenas dataset list"
Sleep 500ms
Enter
Sleep 3s

Hide
Type "clear"
Enter
Show

Type "truenas dataset delete tank/demo"
Sleep 500ms
Enter
Sleep 4s

Type "y"
Sleep 500ms
Enter
Sleep 4s

Type "truenas dataset list -o json | head -8"
Sleep 500ms
Enter
Sleep 5s
