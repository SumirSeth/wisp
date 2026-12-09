# Captures the dock and the launcher over a bright test pattern into target\shots.
# The 'reel' state records the hidden dock sliding in and growing into the
# launcher as numbered frames in target\shots\reel, in slow motion: divide
# the times in times.txt by -Slowdown to play it at real speed.
# Run from the repository root after:
#   cargo build --release --example launcher_demo --features perf-trace
param([string]$Prefix = 'shot', [string]$Demo = 'target\release\examples\launcher_demo.exe', [string]$Phase = 'now', [string[]]$Themes = @('dark','light'), [int[]]$Dpis = @(96,120), [string[]]$States = @('dock','launcher'), [ValidateSet('pattern','wallpaper')][string]$Backdrop = 'pattern', [ValidateSet('bottom','left','right')][string]$Edge = 'bottom', [string]$Query = '', [int]$WaitSeconds = 3, [int]$Slowdown = 4, [switch]$PanelBounds)
$ErrorActionPreference = 'Stop'
New-Item -ItemType Directory -Force 'target\shots' | Out-Null
Add-Type -AssemblyName System.Windows.Forms,System.Drawing
Add-Type -ReferencedAssemblies System.Windows.Forms,System.Drawing @'
using System;
using System.Drawing;
using System.Runtime.InteropServices;
using System.Windows.Forms;
public static class CaptureBounds {
 [StructLayout(LayoutKind.Sequential)] struct Rect { public int X, Y, R, B; }
 delegate bool WindowCallback(IntPtr window, IntPtr data);
 [DllImport("user32.dll")] static extern bool EnumWindows(WindowCallback callback, IntPtr data);
 [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr window);
 [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr window, out Rect rect);
 [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr window, out uint pid);
 [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetWindowText(IntPtr window, System.Text.StringBuilder text, int count);
 [DllImport("user32.dll")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
 public static Rectangle Find(uint pid, string title) {
  Rectangle found = Rectangle.Empty;
  EnumWindows((window, data) => {
   uint owner;
   GetWindowThreadProcessId(window, out owner);
   if (owner != pid || !IsWindowVisible(window)) return true;
   var text = new System.Text.StringBuilder(256);
   GetWindowText(window, text, text.Capacity);
   Rect rect;
   if (text.ToString() != title || !GetWindowRect(window, out rect)) return true;
   found = Rectangle.FromLTRB(rect.X, rect.Y, rect.R, rect.B);
   return false;
  }, IntPtr.Zero);
  return found;
 }
}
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
$previousDpiContext = [CaptureBounds]::SetThreadDpiAwarenessContext([IntPtr](-4))
$form = New-Object CaptureBackdrop
$form.FormBorderStyle = 'None'
$form.StartPosition = 'Manual'
$screen = [Windows.Forms.Screen]::PrimaryScreen.Bounds
$captureHeight = if ($Edge -eq 'bottom') { [Math]::Min(700,$screen.Height) } else { $screen.Height }
$captureTop = $screen.Bottom - $captureHeight
$form.Bounds = New-Object Drawing.Rectangle($screen.Left,$captureTop,$screen.Width,$captureHeight)
$form.TopMost = $true
$form.add_Paint({param($sender,$e)
 if ($Backdrop -eq 'wallpaper') {
  # Soft diagonal gradients, as on a desktop wallpaper, for README images.
  $area = New-Object Drawing.Rectangle(0,0,$sender.Width,$sender.Height)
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
 for($x=0;$x -lt $sender.Width;$x+=80) { for($y=0;$y -lt $sender.Height;$y+=80) {
  $b=New-Object Drawing.SolidBrush([Drawing.ColorTranslator]::FromHtml($colors[(($x/80)+($y/80))%5])); $e.Graphics.FillRectangle($b,$x,$y,80,80); $b.Dispose()
 } }
})
$form.Show()
[Windows.Forms.Application]::DoEvents()
$originalAppData=$env:APPDATA
$originalScenario=$env:WISP_CAPTURE_SCENARIO
$originalDockPart=$env:WISP_CAPTURE_DOCK_PART
try {
 foreach($theme in $Themes) { foreach($dpi in $Dpis) { foreach($state in $States) {
  $env:APPDATA=Join-Path $PWD 'target\capture-data'
  New-Item -ItemType Directory -Force "$env:APPDATA\wisp-demo" | Out-Null
  "theme = `"$theme`"`nposition = `"bottom`"`ndock_edge = `"$Edge`"`ndock = true`ndock_autohide = false`nhide_taskbar = false`nfile_search = false`ncheck_for_updates = false" | Set-Content "$env:APPDATA\wisp-demo\config.toml"
  $env:WISP_CAPTURE='1'; $env:DOCK_DEMO_DPI="$dpi"; $env:WISP_CAPTURE_QUERY=if($Query) {$Query} elseif($state -eq 'results8') {'e'} elseif($state -eq 'results1') {'zzzzzzzz'} else {'time'}; $env:WISP_FRAME_TIMING='1'; $env:WISP_CAPTURE_ROWS=if($state.StartsWith('results')) {$state.Substring(7)} else {'3'}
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
  $env:WISP_CAPTURE_SCENARIO = if ($state -in 'now','sound','windows','thumbnails','flyout') { $state } else { $originalScenario }
  $env:WISP_CAPTURE_DOCK_PART = if ($state -eq 'tooltip') { 'status' } elseif ($state -eq 'desktops') { 'desktops' } else { $originalDockPart }
  $env:WISP_CAPTURE_SOURCE = $form.Handle.ToInt64().ToString()
  $arg = if($state.StartsWith('results') -or $state -in 'launcher','now','sound' -or $state.StartsWith('morph')) { '--show' } else { '--capture' }
  $env:WISP_CAPTURE_DURATION_MS="$($WaitSeconds * 1000 + 1500)"
  $p=Start-Process $Demo -ArgumentList $arg -PassThru -WindowStyle Hidden -RedirectStandardError (Join-Path $PWD "target\shots\$Prefix-$Phase-$state-$theme-$dpi.log")
  $until=[DateTime]::UtcNow.AddSeconds($WaitSeconds)
  while([DateTime]::UtcNow -lt $until) { [Windows.Forms.Application]::DoEvents(); Start-Sleep -Milliseconds 30 }
  $bmp=New-Object Drawing.Bitmap($screen.Width,$captureHeight)
  $g=[Drawing.Graphics]::FromImage($bmp)
  $g.CopyFromScreen($screen.Left,$captureTop,0,0,$bmp.Size)
  $path=Join-Path $PWD "target\shots\$Prefix-$Phase-$state-$theme-$dpi.png"
  $bmp.Save($path,[Drawing.Imaging.ImageFormat]::Png); $g.Dispose(); $bmp.Dispose()
  $bounds = if ($PanelBounds) {
   $title = switch ($state) {
    { $_ -in 'windows','thumbnails' } { 'Wisp Dock windows' }
    'flyout' { 'Notification area' }
    { $_ -in 'tooltip','desktops' } { 'Wisp Dock tooltip' }
    default { 'Wisp capture' }
   }
   [CaptureBounds]::Find($p.Id, $title)
  }
  if (!$p.WaitForExit(10000)) { throw "Capture PID $($p.Id) did not exit" }
  if ($PanelBounds) {
   if ($bounds.Width -le 1 -or $bounds.Height -le 1) { throw "Missing $state surface in PID $($p.Id)" }
   "$($bounds.Left - $screen.Left),$($bounds.Top - $captureTop),$($bounds.Width),$($bounds.Height)" | Set-Content "$path.bounds"
  }
  Write-Output $path
 } } }
} finally {
 $env:APPDATA=$originalAppData
 $env:WISP_CAPTURE_SCENARIO=$originalScenario
 $env:WISP_CAPTURE_DOCK_PART=$originalDockPart
 $form.Close()
 $form.Dispose()
 [void][CaptureBounds]::SetThreadDpiAwarenessContext($previousDpiContext)
 Remove-Item Env:\WISP_CAPTURE,Env:\WISP_CAPTURE_SOURCE,Env:\WISP_CAPTURE_DURATION_MS,Env:\WISP_CAPTURE_QUERY,Env:\DOCK_DEMO_DPI,Env:\WISP_CAPTURE_MORPH,Env:\WISP_CAPTURE_ROWS,Env:\WISP_FRAME_TIMING -ErrorAction SilentlyContinue
}


