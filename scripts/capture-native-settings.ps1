param([Parameter(Mandatory=$true)][string]$Exe,[Parameter(Mandatory=$true)][string]$Name,[switch]$Native,[int]$Wheel=0,[ValidateSet("general","dock","launcher","appearance","search","plugins","about")][string]$Page="general",[switch]$Welcome,[switch]$Advanced,[switch]$Picker,[ValidateSet("none","latest","available","error")][string]$UpdateState="none",[int]$Tab=0,[ValidateSet(0,96,120,144,192)][int]$Dpi=0,[ValidateSet("none","browse","icons","search","store-search","store-empty","official-tooltip","remove-tooltip","remove-confirm","unofficial-confirm","installing","load-failure","hover-open-plugins","hover-install","hover-website","hover-remove","updates","updating")][string]$PluginStoreState="none",[ValidateSet("none","gear","expanded","changed","kinds")][string]$PluginSettingsState="none")
$ErrorActionPreference='Stop'
if($PluginStoreState -ne 'none' -and (!$Native -or $Page -ne 'plugins' -or $Welcome)) {
 throw 'Plugin store captures require -Native -Page plugins.'
}
if($PluginSettingsState -ne 'none' -and (!$Native -or $Page -ne 'plugins' -or $Welcome -or $PluginStoreState -ne 'none')) {
 throw 'Plugin settings captures require -Native -Page plugins and no plugin store state.'
}
Add-Type -AssemblyName System.Drawing
if (-not ('SettingsWindowCapture' -as [type])) {
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class SettingsWindowCapture {
 [StructLayout(LayoutKind.Sequential)] public struct Rect { public int Left,Top,Right,Bottom; }
 public delegate bool EnumProc(IntPtr hwnd, IntPtr param);
 [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb,IntPtr p);
 [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hwnd,out uint pid);
 [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hwnd);
 [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hwnd,out Rect rect);
 [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr hwnd,uint message,IntPtr wparam,IntPtr lparam);
 [DllImport("user32.dll")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
 [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr hwnd);
 [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr hwnd,IntPtr after,int x,int y,int width,int height,uint flags);
 [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr hwnd,IntPtr dc,uint flags);
}
'@
}
if (-not ('DpapiFixture' -as [type])) {
Add-Type @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
public static class DpapiFixture {
 [StructLayout(LayoutKind.Sequential)] public struct Blob { public int cbData; public IntPtr pbData; }
 [DllImport("crypt32.dll", SetLastError=true)] static extern bool CryptProtectData(ref Blob pIn, IntPtr desc, IntPtr entropy, IntPtr reserved, IntPtr prompt, int flags, out Blob pOut);
 [DllImport("kernel32.dll")] static extern IntPtr LocalFree(IntPtr h);
 public static string Protect(string text) {
  var bytes=System.Text.Encoding.UTF8.GetBytes(text);
  var input=new Blob{cbData=bytes.Length,pbData=Marshal.AllocHGlobal(bytes.Length)};
  Marshal.Copy(bytes,0,input.pbData,bytes.Length);
  Blob output;
  if(!CryptProtectData(ref input,IntPtr.Zero,IntPtr.Zero,IntPtr.Zero,IntPtr.Zero,0,out output)) throw new Win32Exception();
  var result=new byte[output.cbData]; Marshal.Copy(output.pbData,result,0,output.cbData);
  LocalFree(output.pbData); Marshal.FreeHGlobal(input.pbData);
  var hex=new System.Text.StringBuilder(result.Length*2);
  foreach(var b in result) hex.Append(b.ToString("x2"));
  return "dpapi:"+hex.ToString();
 }
}
'@
}
$shots=Join-Path $PSScriptRoot $(if($PluginSettingsState -ne 'none') {'../target/plugin-settings-shots'} elseif($PluginStoreState -eq 'none') {'../target/native-settings-shots'} else {'../target/plugin-store-shots'})
New-Item -ItemType Directory -Force $shots | Out-Null
foreach($theme in 'dark','light') {
 $root=[IO.Path]::GetFullPath((Join-Path $shots "$Name-$theme-data"))
 $data=Join-Path $root 'wisp';New-Item -ItemType Directory -Force $data | Out-Null
 $config=Join-Path $data 'config.toml'
 $text=Get-Content (Join-Path $PSScriptRoot '../src/default-config.toml') -Raw
 $text=$text -replace '(?m)^theme\s*=.*$',"theme = `"$theme`""
 if($Page -eq 'appearance') {$text=$text -replace '(?m)^dock_color\s*=.*$', 'dock_color = "#1E3A8ABF"'}
 $text=$text -replace '(?m)^check_for_updates\s*=.*$','check_for_updates = false'
 [IO.File]::WriteAllText($config,$text)
 $start=New-Object Diagnostics.ProcessStartInfo
 $start.FileName=(Resolve-Path $Exe).Path
 $start.UseShellExecute=$false
 $start.RedirectStandardError=$true
 $start.EnvironmentVariables['APPDATA']=$root
 if($Native) {$start.EnvironmentVariables['LOCALAPPDATA']=$root}
 if($PluginStoreState -ne 'none') {
  $showUpdates=$PluginStoreState -in 'updates','updating'
  $start.EnvironmentVariables['WISP_PLUGIN_STORE_FIXTURE']=if($showUpdates) {'updates'} elseif($PluginStoreState -eq 'load-failure') {'failed'} elseif($PluginStoreState -eq 'icons') {'icons'} else {'ready'}
  $package=Join-Path $data 'plugins/media@wisp'
  New-Item -ItemType Directory -Force $package | Out-Null
  [IO.File]::WriteAllText((Join-Path $package 'plugin.toml'), @'
id = 'media@wisp'
api = '0.1'
name = 'Media'
description = 'What is playing in the dock.'
extension = 'tray-flyout'
presentation = 'list'
'@)
  if($PluginStoreState -eq 'icons') {
   [IO.File]::AppendAllText((Join-Path $package 'plugin.toml'),"`nicon = 'icon.png'`nversion = '0.2.0'`n")
   Copy-Item -LiteralPath (Join-Path $PSScriptRoot '../tests/fixtures/plugins/media-icon.png') -Destination (Join-Path $package 'icon.png')
   $fallback=Join-Path $data 'plugins/color-picker@wisp'
   New-Item -ItemType Directory -Force $fallback | Out-Null
   [IO.File]::WriteAllText((Join-Path $fallback 'plugin.toml'), @'
id = 'color-picker@wisp'
api = '0.1'
name = 'Color Picker'
description = 'Pick a color from the dock.'
extension = 'dock-apps'
presentation = 'labelled'
'@)
  }
  if($showUpdates) {
   $settingsFixture=Get-Content -LiteralPath (Join-Path $PSScriptRoot '../tests/fixtures/plugins/tray-list@wisp/plugin.toml') -Raw
   $setting=$settingsFixture.Substring($settingsFixture.IndexOf('[[setting]]'))
   [IO.File]::AppendAllText((Join-Path $package 'plugin.toml'),"`n`n$setting")
   [IO.File]::WriteAllText((Join-Path $package 'old.dat'),'Original package asset')
  }
 }
 if($PluginSettingsState -ne 'none') {
  $start.EnvironmentVariables['WISP_PLUGIN_STORE_FIXTURE']='ready'
  foreach($id in 'labelled-icons@wisp','tray-list@wisp') {
   $package=Join-Path $data "plugins/$id"
   New-Item -ItemType Directory -Force $package | Out-Null
   Copy-Item -LiteralPath (Join-Path $PSScriptRoot "../tests/fixtures/plugins/$id/plugin.toml") -Destination $package
  }
  if($PluginSettingsState -eq 'kinds') {
   $package=Join-Path $data 'plugins/kitchen-sink@wisp'
   New-Item -ItemType Directory -Force $package | Out-Null
   [IO.File]::WriteAllText((Join-Path $package 'plugin.toml'), @'
id = 'kitchen-sink@wisp'
name = 'Kitchen Sink'
description = 'Every setting kind.'
api = '0.1'
extension = 'dock-section'
executable = 'kitchen-sink.exe'

[[section]]
id = 'main'
name = 'Kitchen Sink'

[[setting]]
key = 'step'
label = 'Step'
type = 'choice'
default = '5'
choices = [{ value = '1', label = '1 minute' }, { value = '5', label = '5 minutes' }, { value = '10', label = '10 minutes' }]

[[setting]]
key = 'volume'
label = 'Volume'
type = 'slider'
default = 50
min = 0
max = 100
step = 5
unit = '%'

[[setting]]
key = 'accent'
label = 'Accent'
type = 'color'
default = '#1E3A8A'

[[setting]]
key = 'folder'
label = 'Folder'
type = 'path'
default = ''
folder = true

[[setting]]
key = 'token'
label = 'Token'
type = 'secret'
default = ''

[[shortcut]]
id = 'start-stop'
name = 'Start or stop'

[[shortcut]]
id = 'reset'
name = 'Reset'
default = 'Win+Alt+R'

[[shortcut]]
id = 'clash'
name = 'Launcher clash'
default = 'Alt+Space'
'@)
   $token=[DpapiFixture]::Protect('hunter2')
   Add-Content -LiteralPath $config -Value "`n[plugin-settings.`"kitchen-sink@wisp`"]`ntoken = `"$token`""
  }
 }
 $start.EnvironmentVariables['WISP_RELEASE_URL']='file:///nonexistent-native-settings-fixture.json'
 $start.Arguments=if($Native) {"--settings --config `"$config`" --page $Page"} else {"--page $Page"}
 if($Native -and $Dpi) {$start.Arguments += " --dpi $Dpi"}
 if($Welcome) {$start.Arguments += " --welcome"}
 if($UpdateState -ne 'none') {
  $fixture=Join-Path $root 'release.json'
  $tag=if($UpdateState -eq 'latest'){'v0.0.0'}else{'v99.0.0'}
  if($UpdateState -eq 'error') { Set-Content $fixture 'broken release response' } else {
   @{tag_name=$tag;html_url='https://example.invalid/fixture';assets=@()} | ConvertTo-Json | Set-Content $fixture
  }
  $start.EnvironmentVariables['WISP_RELEASE_URL']="file://$fixture"
  $start.EnvironmentVariables['WISP_SETTINGS_FIXTURE']='1'
 }
 $process=[Diagnostics.Process]::Start($start)
 $previousDpiContext=[SettingsWindowCapture]::SetThreadDpiAwarenessContext([IntPtr](-4))
 try {
  if(!$Native) {Start-Sleep -Seconds 12}
  $script:settingsCaptureHandle=[IntPtr]::Zero
  $ownedProcess=$process.Id
  $deadline=[DateTime]::UtcNow.AddSeconds(8)
  do {
   [SettingsWindowCapture]::EnumWindows({param($h,$p) [uint32]$windowProcess=0;[void][SettingsWindowCapture]::GetWindowThreadProcessId($h,[ref]$windowProcess);if($windowProcess -eq $ownedProcess -and [SettingsWindowCapture]::IsWindowVisible($h)) {$script:settingsCaptureHandle=$h;return $false};return $true},[IntPtr]::Zero) | Out-Null
   if($script:settingsCaptureHandle -ne [IntPtr]::Zero -or $process.HasExited) {break}
   Start-Sleep -Milliseconds 150
  } while([DateTime]::UtcNow -lt $deadline)
  if($script:settingsCaptureHandle -eq [IntPtr]::Zero) {if(!$process.HasExited) {$process.Kill();$process.WaitForExit()};throw "No Settings window for process $ownedProcess (exit code $($process.ExitCode)). $($process.StandardError.ReadToEnd())"}
  if($Native) {Start-Sleep -Milliseconds 400}
  if($PluginStoreState -ne 'none') {
   # Resize and send input only to the window owned by the capture process.
   $bounds=New-Object SettingsWindowCapture+Rect
   [void][SettingsWindowCapture]::GetWindowRect($script:settingsCaptureHandle,[ref]$bounds)
   $scale=if($Dpi){$Dpi/96.0}else{[SettingsWindowCapture]::GetDpiForWindow($script:settingsCaptureHandle)/96.0}
   $height=if($showUpdates){800}else{740}
   [void][SettingsWindowCapture]::SetWindowPos($script:settingsCaptureHandle,[IntPtr]::Zero,0,0,($bounds.Right-$bounds.Left),[int]($height * $scale),0x16)
   $steps=switch($PluginStoreState) {
    'search' {1}
    'store-search' {12}
    'store-empty' {12}
    'official-tooltip' {8}
    'remove-tooltip' {9}
    'remove-confirm' {9}
    'installing' {16}
    'updating' {8}
    'unofficial-confirm' {19}
    default {0}
   }
   for($k=0;$k -lt $steps;$k++) {[void][SettingsWindowCapture]::PostMessageW($script:settingsCaptureHandle,0x0100,[IntPtr]9,[IntPtr]::Zero)}
   $query=switch($PluginStoreState) {
    'search' {'Media'}
    'store-search' {'color picker'}
    'store-empty' {'calendar'}
   }
   if($query) {
    foreach($letter in $query.ToCharArray()) {[void][SettingsWindowCapture]::PostMessageW($script:settingsCaptureHandle,0x0102,[IntPtr][int]$letter,[IntPtr]::Zero)}
   } elseif($steps -and $PluginStoreState -notin 'official-tooltip','remove-tooltip') {
    [void][SettingsWindowCapture]::PostMessageW($script:settingsCaptureHandle,0x0100,[IntPtr]13,[IntPtr]::Zero)
   }
   Start-Sleep -Milliseconds 250
   $hover=switch($PluginStoreState) {
    # Positions follow controls::layout for the 900 DIP wide Plugins page.
    'hover-open-plugins' {@(774,235)}
    'hover-install' {@(820,446)}
    'hover-website' {@(815,374)}
    'hover-remove' {@(792,172)}
   }
   if($hover) {
    $hx=[int]($hover[0] * $scale);$hy=[int]($hover[1] * $scale)
    $point=[IntPtr](($hy * 65536) + $hx)
    [void][SettingsWindowCapture]::PostMessageW($script:settingsCaptureHandle,0x0200,[IntPtr]::Zero,$point)
    Start-Sleep -Milliseconds 200
   }
  }
  if($PluginSettingsState -ne 'none') {
   $bounds=New-Object SettingsWindowCapture+Rect
   [void][SettingsWindowCapture]::GetWindowRect($script:settingsCaptureHandle,[ref]$bounds)
   $scale=if($Dpi){$Dpi/96.0}else{[SettingsWindowCapture]::GetDpiForWindow($script:settingsCaptureHandle)/96.0}
   [void][SettingsWindowCapture]::SetWindowPos($script:settingsCaptureHandle,[IntPtr]::Zero,0,0,($bounds.Right-$bounds.Left),[int](740 * $scale),0x16)
   Start-Sleep -Milliseconds 300
   if($PluginSettingsState -eq 'kinds') {
    # Search, navigation, then the first package's switch, Remove and Settings.
    for($k=0;$k -lt 10;$k++) {[void][SettingsWindowCapture]::PostMessageW($script:settingsCaptureHandle,0x0100,[IntPtr]9,[IntPtr]::Zero)}
    [void][SettingsWindowCapture]::PostMessageW($script:settingsCaptureHandle,0x0100,[IntPtr]13,[IntPtr]::Zero)
    Start-Sleep -Milliseconds 500
   } elseif($PluginSettingsState -ne 'gear') {
    # Search, navigation, then the first package's switch, Remove and Settings.
    for($k=0;$k -lt 10;$k++) {[void][SettingsWindowCapture]::PostMessageW($script:settingsCaptureHandle,0x0100,[IntPtr]9,[IntPtr]::Zero)}
    [void][SettingsWindowCapture]::PostMessageW($script:settingsCaptureHandle,0x0100,[IntPtr]13,[IntPtr]::Zero)
    if($PluginSettingsState -eq 'changed') {
     [void][SettingsWindowCapture]::PostMessageW($script:settingsCaptureHandle,0x0100,[IntPtr]9,[IntPtr]::Zero)
     [void][SettingsWindowCapture]::PostMessageW($script:settingsCaptureHandle,0x0100,[IntPtr]39,[IntPtr]::Zero)
     $saveDeadline=[DateTime]::UtcNow.AddSeconds(5)
     do {
      $saved=(Get-Content -LiteralPath $config -Raw) -match '(?m)^max-width = 162\r?$'
      if(!$saved) {Start-Sleep -Milliseconds 100}
     } until($saved -or [DateTime]::UtcNow -ge $saveDeadline)
     if(!$saved) {throw 'The capture slider did not save the changed value.'}
    }
    # First package setting or Reset, then the second package's switch, Remove and Settings.
    for($k=0;$k -lt 4;$k++) {[void][SettingsWindowCapture]::PostMessageW($script:settingsCaptureHandle,0x0100,[IntPtr]9,[IntPtr]::Zero)}
    [void][SettingsWindowCapture]::PostMessageW($script:settingsCaptureHandle,0x0100,[IntPtr]13,[IntPtr]::Zero)
    Start-Sleep -Milliseconds 500
   }
  }
  if($Advanced -and !$Native -and $Page -eq 'appearance') {
   # Messages go only to the window owned by the child process above.
   $x=400;$y=if($Native){290}else{250}
   $point=[IntPtr](($y -shl 16) -bor $x)
   [void][SettingsWindowCapture]::PostMessageW($script:settingsCaptureHandle,0x0201,[IntPtr]1,$point)
   [void][SettingsWindowCapture]::PostMessageW($script:settingsCaptureHandle,0x0202,[IntPtr]0,$point)
   Start-Sleep -Milliseconds 300
  }
  if($Picker -and $Native -and $Page -eq 'appearance') {
   $scale=if($Dpi){$Dpi/96.0}else{[SettingsWindowCapture]::GetDpiForWindow($script:settingsCaptureHandle)/96.0}
   $point=[IntPtr](([int](500 * $scale) -shl 16) -bor [int](450 * $scale))
   [void][SettingsWindowCapture]::PostMessageW($script:settingsCaptureHandle,0x0201,[IntPtr]1,$point)
   [void][SettingsWindowCapture]::PostMessageW($script:settingsCaptureHandle,0x0202,[IntPtr]0,$point)
   Start-Sleep -Milliseconds 300
  }
  # -Tab N presses Tab N times in the child's window to show the keyboard focus ring.
  for($k=0;$k -lt $Tab;$k++) {[void][SettingsWindowCapture]::PostMessageW($script:settingsCaptureHandle,0x0100,[IntPtr]9,[IntPtr]::Zero)}
  if($Tab) {Start-Sleep -Milliseconds 200}
  # -Wheel N scrolls the window down N notches before the capture.
  for($k=0;$k -lt $Wheel;$k++) {[void][SettingsWindowCapture]::PostMessageW($script:settingsCaptureHandle,0x020A,[IntPtr](-120 -shl 16),[IntPtr]::Zero)}
  if($Wheel) {Start-Sleep -Milliseconds 400}
  $rect=New-Object SettingsWindowCapture+Rect
  [void][SettingsWindowCapture]::GetWindowRect($script:settingsCaptureHandle,[ref]$rect)
  $bitmap=New-Object Drawing.Bitmap(($rect.Right-$rect.Left),($rect.Bottom-$rect.Top))
  $graphics=[Drawing.Graphics]::FromImage($bitmap)
  $dc=$graphics.GetHdc()
  try {$ok=[SettingsWindowCapture]::PrintWindow($script:settingsCaptureHandle,$dc,2)} finally {$graphics.ReleaseHdc($dc)}
  if(!$ok) {throw "PrintWindow failed for the Settings window owned by process $ownedProcess"}
  $path=Join-Path $shots "$Name-$theme.png"
  $bitmap.Save($path,[Drawing.Imaging.ImageFormat]::Png)
  $graphics.Dispose();$bitmap.Dispose()
  Write-Output "$path (PrintWindow=$ok)"
 } finally {
  if($previousDpiContext -ne [IntPtr]::Zero) {[void][SettingsWindowCapture]::SetThreadDpiAwarenessContext($previousDpiContext)}
  if(!$process.HasExited -and $script:settingsCaptureHandle -ne [IntPtr]::Zero) {
   [void][SettingsWindowCapture]::PostMessageW($script:settingsCaptureHandle,0x10,[IntPtr]::Zero,[IntPtr]::Zero)
   $closed=$process.WaitForExit(3000)
   Write-Output "Settings closed through WM_CLOSE: $closed"
  }
  if(!$process.HasExited) {$process.Kill();$process.WaitForExit()};$process.Dispose()
 }
}

# Keep the original pixels; put the two window-only captures beside each other.
if($Native) {
 foreach($theme in 'dark','light') {
  $reference=Join-Path $shots "old-$Page-$(if($Wheel){'scrolled'}else{'top'})-$theme.png"
  if($Welcome) {$reference=Join-Path $shots "old-welcome-$theme.png"}
  $current=Join-Path $shots "$Name-$theme.png"
  if((Test-Path $reference) -and (Test-Path $current)) {
   $old=[Drawing.Image]::FromFile($reference);$new=[Drawing.Image]::FromFile($current)
   try {
    $comparison=New-Object Drawing.Bitmap(($old.Width+$new.Width),([Math]::Max($old.Height,$new.Height)+32))
    $g=[Drawing.Graphics]::FromImage($comparison)
    $font=New-Object Drawing.Font('Segoe UI',12)
    try {
     $g.Clear([Drawing.Color]::FromArgb(32,32,32))
     $g.DrawString('Current Settings (GPUI)',$font,[Drawing.Brushes]::White,8,4)
     $g.DrawString('Native Settings (Direct2D)',$font,[Drawing.Brushes]::White,($old.Width+8),4)
     $g.DrawImageUnscaled($old,0,32);$g.DrawImageUnscaled($new,$old.Width,32)
     $comparisonName=if($Picker){"comparison-appearance-picker-$theme.png"}elseif($Welcome){"comparison-welcome-$theme.png"}else{"comparison-$Page-$(if($Wheel){'scrolled'}else{'top'})-$theme.png"}
     $comparison.Save((Join-Path $shots $comparisonName),[Drawing.Imaging.ImageFormat]::Png)
    } finally {$font.Dispose();$g.Dispose();$comparison.Dispose()}
   } finally {$old.Dispose();$new.Dispose()}
  }
 }
}
