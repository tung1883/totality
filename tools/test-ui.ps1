# The UI's own tests (plain logic, no window): the quick window's action list and keys. Needs Node 18 or newer.
node --test "$PSScriptRoot\..\app\ui\test\*.test.mjs"
exit $LASTEXITCODE
