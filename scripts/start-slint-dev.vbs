Option Explicit
' Hidden launcher for the Slint dev build: no node.exe console window.
' Keep ASCII-only: cscript/wscript reads ANSI by default.
Dim sh, fso, root, node, script, cmd, i
Set sh = CreateObject("WScript.Shell")
Set fso = CreateObject("Scripting.FileSystemObject")
root = fso.GetParentFolderName(fso.GetParentFolderName(WScript.ScriptFullName))
node = sh.ExpandEnvironmentStrings("%ProgramFiles%\nodejs\node.exe")
If Not fso.FileExists(node) Then node = "node.exe"
script = fso.BuildPath(root, "scripts\start-slint-dev.mjs")
cmd = """" & node & """ """ & script & """"
For i = 0 To WScript.Arguments.Count - 1
  cmd = cmd & " """ & WScript.Arguments(i) & """"
Next
' Style 0 = hidden: no node.exe console window, no wscript message box.
sh.Run cmd, 0, False
