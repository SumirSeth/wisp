# Captures the dock and the launcher over a bright test pattern into target\shots.
# The 'reel' state records the hidden dock sliding in and growing into the
# launcher as numbered frames in target\shots\reel, in slow motion: divide
# the times in times.txt by -Slowdown to play it at real speed.
# Run from the repository root after:
#   cargo build --release --example launcher_demo --features perf-trace
# -Backdrop image -Image <path> draws a picture behind them instead, scaled to
# fill the backdrop and cropped, not stretched.
# -Mock fills the dock with common Windows apps and tray icons and puts the
# clock first, instead of showing the apps running on this PC.
# -Plugins enables packages staged under target/capture-data/wisp-demo/plugins.
# -PluginSettings appends plugin settings TOML, such as a [plugin-settings] table.
# The 'now' state opens the Now surface.
param([string]$Prefix = 'shot', [string]$Demo = 'target\release\examples\launcher_demo.exe', [string]$Phase = 'now', [string[]]$Themes = @('dark','light'), [int[]]$Dpis = @(96,120), [string[]]$States = @('dock','launcher'), [ValidateSet('pattern','wallpaper','image')][string]$Backdrop = 'pattern', [string]$Image = '', [switch]$Mock, [string]$Query = '', [int]$WaitSeconds = 3, [int]$Slowdown = 4, [int]$Transparency = -1, [string]$DockPart = '', [string[]]$Plugins = @(), [string]$PluginSettings = '', [switch]$Strip)
$ErrorActionPreference = 'Stop'
New-Item -ItemType Directory -Force 'target\shots' | Out-Null
Add-Type -AssemblyName System.Windows.Forms,System.Drawing
Add-Type -ReferencedAssemblies System.Windows.Forms,System.Drawing @'
using System;
using System.Windows.Forms;
public static class ReelRecorder {
 public static int Record(int x, int y, int w, int h, int ms, int interval, string dir) {
  var frames = new System.Collections.Generic.List<System.Drawing.Bitmap>();
  var times = new System.Collections.Generic.List<long>();
  var clock = System.Diagnostics.Stopwatch.StartNew();
  while (clock.ElapsedMilliseconds < ms) {
   long start = clock.ElapsedMilliseconds;
   var b = new System.Drawing.Bitmap(w, h);
   using (var g = System.Drawing.Graphics.FromImage(b)) { g.CopyFromScreen(x, y, 0, 0, b.Size); }
   frames.Add(b); times.Add(start);
   long wait = interval - (clock.ElapsedMilliseconds - start);
   if (wait > 0) System.Threading.Thread.Sleep((int)wait);
  }
  System.IO.Directory.CreateDirectory(dir);
  var log = new System.Text.StringBuilder();
  for (int i = 0; i < frames.Count; i++) {
   frames[i].Save(System.IO.Path.Combine(dir, i.ToString("D4") + ".png"), System.Drawing.Imaging.ImageFormat.Png);
   frames[i].Dispose();
   log.AppendLine(times[i].ToString());
  }
  System.IO.File.WriteAllText(System.IO.Path.Combine(dir, "times.txt"), log.ToString());
  return frames.Count;
 }
}
public class CaptureBackdrop : Form {
 protected override bool ShowWithoutActivation { get { return true; } }
 protected override CreateParams CreateParams { get { var p=base.CreateParams; p.ExStyle |= 0x08000000; return p; } }
}
'@
$form = New-Object CaptureBackdrop
$form.FormBorderStyle = 'None'
$form.StartPosition = 'Manual'
$screen = [Windows.Forms.Screen]::PrimaryScreen.Bounds
$form.Bounds = New-Object Drawing.Rectangle($screen.Left,($screen.Bottom-700),$screen.Width,700)
$form.TopMost = $true
$picture = $null
if ($Backdrop -eq 'image') {
 if (-not $Image) { throw '-Backdrop image needs -Image <path>.' }
 $picture = [Drawing.Image]::FromFile((Resolve-Path -LiteralPath $Image).Path)
}
$form.add_Paint({param($sender,$e)
 if ($picture) {
  # Cover the backdrop: scale to fill it, centered, and crop the overflow.
  $scale = [Math]::Max($sender.Width/$picture.Width, 700/$picture.Height)
  $w = $picture.Width*$scale; $h = $picture.Height*$scale
  $e.Graphics.InterpolationMode = 'HighQualityBicubic'
  $e.Graphics.DrawImage($picture, [single](($sender.Width-$w)/2), [single]((700-$h)/2), [single]$w, [single]$h)
  return
 }
 if ($Backdrop -eq 'wallpaper') {
  # Soft diagonal gradients, as on a desktop wallpaper, for README images.
  $area = New-Object Drawing.Rectangle(0,0,$sender.Width,700)
  $b = New-Object Drawing.Drawing2D.LinearGradientBrush($area,[Drawing.ColorTranslator]::FromHtml('#1b2a6b'),[Drawing.ColorTranslator]::FromHtml('#c2577a'),20.0)
  $blend = New-Object Drawing.Drawing2D.ColorBlend(3)
  $blend.Colors = @([Drawing.ColorTranslator]::FromHtml('#14204f'),[Drawing.ColorTranslator]::FromHtml('#5b3f9e'),[Drawing.ColorTranslator]::FromHtml('#e08a6b'))
  $blend.Positions = @(0.0,0.55,1.0)
  $b.InterpolationColors = $blend
  $e.Graphics.FillRectangle($b,$area); $b.Dispose()
  return
 }
 # A bright pattern shows how much the acrylic blur lets through.
 $colors = @('#ff345c','#ffd731','#25dfbe','#35a8ff','#ae67ff')
 for($x=0;$x -lt $sender.Width;$x+=80) { for($y=0;$y -lt 700;$y+=80) {
  $b=New-Object Drawing.SolidBrush([Drawing.ColorTranslator]::FromHtml($colors[(($x/80)+($y/80))%5])); $e.Graphics.FillRectangle($b,$x,$y,80,80); $b.Dispose()
 } }
})
$order = if ($Mock) { "`ndock_order = ['clock', 'launcher', 'apps', 'tray', 'status', 'sound', 'battery', 'wifi', 'bluetooth']" } else { '' }
$form.Show()
[Windows.Forms.Application]::DoEvents()
$pluginConfig = if ($Plugins) {
 "`n[plugins]`n" + (($Plugins | ForEach-Object { '"{0}" = true' -f $_ }) -join "`n")
} else { '' }
$originalAppData=$env:APPDATA
try {
 foreach($theme in $Themes) { foreach($dpi in $Dpis) { foreach($state in $States) {
  $env:APPDATA=Join-Path $PWD 'target\capture-data'
  New-Item -ItemType Directory -Force "$env:APPDATA\wisp-demo" | Out-Null
  "theme = `"$theme`"`nposition = `"bottom`"`ndock = true`ndock_autohide = $(if($state -eq 'reel') {'true'} else {'false'})`nhide_taskbar = false`nfile_search = false`ncheck_for_updates = false$(if($Transparency -ge 0) {"`ntransparency = $Transparency"})$order$pluginConfig$(if ($PluginSettings) { "`n$PluginSettings" })" | Set-Content "$env:APPDATA\wisp-demo\config.toml"
  $env:WISP_CAPTURE='1'; if ($Mock) { $env:WISP_CAPTURE_MOCK='1' }; $env:DOCK_DEMO_DPI="$dpi"; $env:WISP_CAPTURE_QUERY=if($Query) {$Query} elseif($state -eq 'results8') {'e'} elseif($state -eq 'results1') {'zzzzzzzz'} else {'time'}; $env:WISP_FRAME_TIMING='1'; $env:WISP_CAPTURE_ROWS=if($state.StartsWith('results')) {$state.Substring(7)} else {'3'}
  if ($DockPart) { $env:WISP_CAPTURE_DOCK_PART=$DockPart } else { Remove-Item Env:\WISP_CAPTURE_DOCK_PART -ErrorAction SilentlyContinue }
  if ($state.StartsWith('morph')) { $env:WISP_CAPTURE_MORPH=([int]$state.Substring(5)/100.0).ToString([Globalization.CultureInfo]::InvariantCulture) } else { Remove-Item Env:\WISP_CAPTURE_MORPH -ErrorAction SilentlyContinue }
  if ($state -eq 'reel') {
   Remove-Item Env:\WISP_CAPTURE_QUERY -ErrorAction SilentlyContinue
   $env:WISP_CAPTURE_SCENARIO='reel'; $env:WISP_CAPTURE_SLOWDOWN="$Slowdown"
   # 4 s for the app icons to load, then 81 steps of 50 ms, slowed down.
   $reel=81*50*$Slowdown
   $env:WISP_CAPTURE_DURATION_MS="$(4000+$reel+1500)"
   $dir=Join-Path $PWD "target\shots\reel"
   Remove-Item -Recurse -Force $dir -ErrorAction SilentlyContinue
   $p=Start-Process $Demo -ArgumentList '--capture' -PassThru -WindowStyle Hidden -RedirectStandardError (Join-Path $PWD "target\shots\$Prefix-reel.log")
   $width=[int](1100*$dpi/120); $height=[int](420*$dpi/120)
   # The demo starts the sequence after 4 s, once the app icons have loaded.
   Start-Sleep -Milliseconds 3700
   $count=[ReelRecorder]::Record($screen.Left+($screen.Width-$width)/2, $screen.Bottom-$height, $width, $height, $reel+2000, 40, $dir)
   $p.WaitForExit()
   Remove-Item Env:\WISP_CAPTURE_SCENARIO,Env:\WISP_CAPTURE_SLOWDOWN,Env:\WISP_CAPTURE_DURATION_MS -ErrorAction SilentlyContinue
   Write-Output "$dir ($count frames)"
   continue
  }
  if ($state -eq 'now') {
   $env:WISP_CAPTURE_SCENARIO = 'now'
   Remove-Item Env:\WISP_CAPTURE_QUERY -ErrorAction SilentlyContinue
  } else { Remove-Item Env:\WISP_CAPTURE_SCENARIO -ErrorAction SilentlyContinue }
  $arg = if($state.StartsWith('results') -or $state -eq 'launcher' -or $state.StartsWith('morph')) { '--show' } else { '--capture' }
  if ($Strip) {
   # Records a held dock state slowed down, for a reveal's frames.
   $env:WISP_CAPTURE_SLOWDOWN="$Slowdown"
   $env:WISP_CAPTURE_DURATION_MS="$(($WaitSeconds + 3) * 1000)"
   $dir=Join-Path $PWD "target\shots\strip-$Prefix-$state-$theme-$dpi"
   Remove-Item -Recurse -Force $dir -ErrorAction SilentlyContinue
   $p=Start-Process $Demo -ArgumentList $arg -PassThru -WindowStyle Hidden -RedirectStandardError (Join-Path $PWD "target\shots\$Prefix-$Phase-$state-$theme-$dpi.log")
   Start-Sleep -Milliseconds 250
   $count=[ReelRecorder]::Record($screen.Left, $screen.Bottom-700, $screen.Width, 700, $Slowdown*1200, 40, $dir)
   $p.WaitForExit()
   Write-Output "$dir ($count frames)"
   continue
  }
  $env:WISP_CAPTURE_DURATION_MS="$($WaitSeconds * 1000 + 1500)"
  $p=Start-Process $Demo -ArgumentList $arg -PassThru -WindowStyle Hidden -RedirectStandardError (Join-Path $PWD "target\shots\$Prefix-$Phase-$state-$theme-$dpi.log")
  $until=[DateTime]::UtcNow.AddSeconds($WaitSeconds)
  while([DateTime]::UtcNow -lt $until) { [Windows.Forms.Application]::DoEvents(); Start-Sleep -Milliseconds 30 }
  $bmp=New-Object Drawing.Bitmap($screen.Width,700)
  $g=[Drawing.Graphics]::FromImage($bmp)
  $g.CopyFromScreen($screen.Left,($screen.Bottom-700),0,0,$bmp.Size)
  $path=Join-Path $PWD "target\shots\$Prefix-$Phase-$state-$theme-$dpi.png"
  $bmp.Save($path,[Drawing.Imaging.ImageFormat]::Png); $g.Dispose(); $bmp.Dispose()
  $p.WaitForExit()
  Write-Output $path
 } } }
} finally { $env:APPDATA=$originalAppData; $form.Close(); $form.Dispose(); if ($picture) { $picture.Dispose() }; Remove-Item Env:\WISP_CAPTURE,Env:\WISP_CAPTURE_MOCK,Env:\WISP_CAPTURE_SCENARIO,Env:\WISP_CAPTURE_DURATION_MS,Env:\WISP_CAPTURE_QUERY,Env:\DOCK_DEMO_DPI,Env:\WISP_CAPTURE_MORPH,Env:\WISP_CAPTURE_ROWS,Env:\WISP_CAPTURE_DOCK_PART,Env:\WISP_CAPTURE_CARD_MS,Env:\WISP_FRAME_TIMING -ErrorAction SilentlyContinue }


