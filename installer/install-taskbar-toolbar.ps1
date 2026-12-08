param(
    [string]$Executable = (Join-Path $PSScriptRoot '..\target\release\clipo.exe')
)

$ErrorActionPreference = 'Stop'
$Executable = (Get-Item -LiteralPath $Executable).FullName
$root = Join-Path $env:LOCALAPPDATA 'Clipo'
$toolbar = Join-Path $root 'Taskbar'
$icons = Join-Path $root 'TaskbarIcons'
New-Item -ItemType Directory -Force -Path $toolbar, $icons | Out-Null

$labels = @('Capture menu', 'Screenshot', 'Record area', 'Extract text', 'History', 'Settings')
if ((Get-UICulture).TwoLetterISOLanguageName -eq 'ru') {
    # Keep this script readable by Windows PowerShell 5 without a Unicode BOM.
    $labels = @(
        [regex]::Unescape('\u041c\u0435\u043d\u044e'),
        [regex]::Unescape('\u0421\u043a\u0440\u0438\u043d\u0448\u043e\u0442'),
        [regex]::Unescape('\u0417\u0430\u043f\u0438\u0441\u044c \u043e\u0431\u043b\u0430\u0441\u0442\u0438'),
        [regex]::Unescape('\u0420\u0430\u0441\u043f\u043e\u0437\u043d\u0430\u0442\u044c \u0442\u0435\u043a\u0441\u0442'),
        [regex]::Unescape('\u0418\u0441\u0442\u043e\u0440\u0438\u044f'),
        [regex]::Unescape('\u041d\u0430\u0441\u0442\u0440\u043e\u0439\u043a\u0438')
    )
}
$actions = @('menu', 'region', 'record-region', 'ocr', 'history', 'settings')
$shell = New-Object -ComObject WScript.Shell
for ($i = 0; $i -lt $actions.Length; $i++) {
    $action = $actions[$i]
    $icon = Join-Path $icons "$action.ico"
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot "taskbar-icons\$action.ico") -Destination $icon -Force
    $shortcut = $shell.CreateShortcut((Join-Path $toolbar ('{0:00} {1}.lnk' -f ($i + 1), $labels[$i])))
    $shortcut.TargetPath = $Executable
    $shortcut.WorkingDirectory = Split-Path -Parent $Executable
    $shortcut.Arguments = "--taskbar=$action"
    $shortcut.IconLocation = "$icon,0"
    $shortcut.Description = $labels[$i]
    $shortcut.Save()
}

Write-Output $toolbar
