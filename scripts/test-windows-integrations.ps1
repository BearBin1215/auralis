param(
  [string]$NsisDirectory = "$env:LOCALAPPDATA\tauri\NSIS-3.13",
  [switch]$BuildOnly
)
$ErrorActionPreference = 'Stop'
$taskRoot = Join-Path $env:TEMP 'auralis-installer-regression'
$taskRegistryRoot = 'Software\AuralisInstallerRegression'
$taskRegistryPath = "HKCU:\$taskRegistryRoot"
New-Item -ItemType Directory -Path $taskRoot -Force | Out-Null
$taskHook = (Resolve-Path (Join-Path $PSScriptRoot '../src-tauri/installer/windows-integrations.nsh')).Path
$taskScript = @'
Unicode true
!include MUI2.nsh
!define AURALIS_REGISTRY_ROOT "Software\AuralisInstallerRegression"
!include "@HOOK@"
!define BUNDLEID "com.auralis.app"
!define MAINBINARYNAME "auralis"
!define INSTALLMODE "currentUser"
!define MANUPRODUCTKEY "Software\AuralisInstallerRegression\Product"
Name "Auralis installer regression"
OutFile "@ROOT@\installer-test.exe"
InstallDir "@ROOT@\Program Files\Auralis"
RequestExecutionLevel user
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_FUNCTION TestFinishNoop
!define MUI_FINISHPAGE_SHOWREADME
!define MUI_FINISHPAGE_SHOWREADME_TEXT "Create desktop shortcut"
!define MUI_FINISHPAGE_SHOWREADME_FUNCTION TestFinishNoop
!insertmacro NSIS_HOOK_PREFINISHPAGE
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro MUI_LANGUAGE "English"
Function .onInit
  SetRegView 64
  SetShellVarContext current
FunctionEnd
Function TestFinishNoop
FunctionEnd
Section
  ${GetOptions} $CMDLINE "/UNREGISTER" $0
  ${IfNot} ${Errors}
    !insertmacro NSIS_HOOK_POSTUNINSTALL
    Goto done
  ${EndIf}
  !insertmacro NSIS_HOOK_PREINSTALL
  !insertmacro NSIS_HOOK_POSTINSTALL
  done:
SectionEnd
'@
$taskScript = $taskScript.Replace('@HOOK@', $taskHook).Replace('@ROOT@', $taskRoot)
$taskScriptPath = Join-Path $taskRoot 'installer-test.nsi'
[IO.File]::WriteAllText($taskScriptPath, $taskScript, [Text.UTF8Encoding]::new($false))
& (Join-Path $NsisDirectory 'makensis.exe') /V2 $taskScriptPath
if ($LASTEXITCODE -ne 0) { throw 'NSIS harness compilation failed' }
if ($BuildOnly) { Write-Output (Join-Path $taskRoot 'installer-test.exe'); return }

function Invoke-InstallerTest([string[]]$Options) {
  $taskProcess = Start-Process -FilePath (Join-Path $taskRoot 'installer-test.exe') -ArgumentList (@('/S') + $Options) -WindowStyle Hidden -Wait -PassThru
  if ($taskProcess.ExitCode -ne 0) { throw "Installer failed: $($taskProcess.ExitCode)" }
}
function Assert-Integration([bool]$Condition, [string]$Message) {
  if (-not $Condition) { throw $Message }
}
function Get-TestValue([string]$Path, [string]$Name = '') {
  $taskKey = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey("$taskRegistryRoot\$Path")
  if (-not $taskKey) { return $null }
  try { return $taskKey.GetValue($Name, $null) } finally { $taskKey.Dispose() }
}
try {
  if (Test-Path -LiteralPath $taskRegistryPath) { Remove-Item -LiteralPath $taskRegistryPath -Recurse -Force }
  New-Item -Path "$taskRegistryPath\Classes\.mp3" -Force | Out-Null
  Set-Item -LiteralPath "$taskRegistryPath\Classes\.mp3" -Value 'ExistingPlayer.MP3'
  Invoke-InstallerTest @()
  Assert-Integration ((Get-TestValue 'Classes\.mp3') -eq 'ExistingPlayer.MP3') 'File association replaced the existing default'
  Assert-Integration ($null -eq (Get-TestValue 'RegisteredApplications' 'Auralis')) 'Default registration must be off on fresh install'
  Assert-Integration (Test-Path -LiteralPath "$taskRegistryPath\Classes\.flac\OpenWithProgids") 'Open With registration is missing'
  Assert-Integration ((Get-TestValue 'Product' 'RegisterDefaultApps') -eq 0) 'Unchecked choice was not persisted'

  Invoke-InstallerTest @('/REGISTERDEFAULTS=1')
  Assert-Integration ($null -ne (Get-TestValue 'RegisteredApplications' 'Auralis')) 'Opt-in registration is missing'
  Assert-Integration ((Get-TestValue 'Clients\Media\Auralis\Capabilities\URLAssociations' 'mswindowsmusic') -eq 'com.auralis.app.Music') 'Music launch protocol is missing'
  foreach ($taskExt in @('mp3','flac','wav','ogg','m4a','aac')) {
    Assert-Integration ((Get-TestValue 'Clients\Media\Auralis\Capabilities\FileAssociations' ".$taskExt") -eq 'com.auralis.app.Audio') "Capability is missing: $taskExt"
  }
  $taskCommand = Get-TestValue 'Classes\com.auralis.app.Audio\shell\open\command'
  Assert-Integration ($taskCommand -match '^".+Program Files.+auralis[.]exe" "%1"$') 'Executable and file argument must both be quoted'

  Invoke-InstallerTest @()
  Assert-Integration ((Get-TestValue 'Product' 'RegisterDefaultApps') -eq 1) 'Upgrade forgot the saved opt-in choice'
  Invoke-InstallerTest @('/REGISTERDEFAULTS=0')
  Assert-Integration ($null -eq (Get-TestValue 'RegisteredApplications' 'Auralis')) 'Opt-out did not remove default candidacy'
  Assert-Integration (Test-Path -LiteralPath "$taskRegistryPath\Classes\com.auralis.app.Audio") 'Opt-out removed Open With support'

  Invoke-InstallerTest @('/REGISTERDEFAULTS=1')
  Invoke-InstallerTest @('/UNREGISTER')
  Assert-Integration ($null -eq (Get-TestValue 'RegisteredApplications' 'Auralis')) 'Uninstall left default registration behind'
  Assert-Integration (-not (Test-Path -LiteralPath "$taskRegistryPath\Classes\com.auralis.app.Audio")) 'Uninstall left the audio ProgID behind'
  Assert-Integration (-not (Test-Path -LiteralPath "$taskRegistryPath\Classes\.flac")) 'Uninstall left empty extension keys behind'
  Assert-Integration ((Get-TestValue 'Classes\.mp3') -eq 'ExistingPlayer.MP3') 'Uninstall changed another player association'
  Write-Output 'PASS: Open With, optional defaults, saved upgrade choice, quoted paths and uninstall cleanup'
} finally {
  if (Test-Path -LiteralPath $taskRegistryPath) { Remove-Item -LiteralPath $taskRegistryPath -Recurse -Force }
}
