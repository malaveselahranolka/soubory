# Usage: uia-test.ps1 -Path <a scratch folder with several items, at least one of them a folder>
#        [-Exe fm.exe] [-View list|icons|tiles|columns] [-Group none|kind|modified|...] [-Bin]
# -Bin also opens the Recycle Bin of the account it runs under, to read the bar above it: only on a test machine.
param([Parameter(Mandatory)][string]$Path, [string]$Exe = '', [string]$View = 'list', [string]$Group = 'none', [switch]$Bin)
. (Join-Path $PSScriptRoot '..\lib\target-dir.ps1'); if (-not $Exe) { $Exe = Join-Path (Get-TargetDir) 'release\fm.exe' }
# UI Automation client test against fm's OWN test window only (FromHandle on its window; never RootElement).
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
# Event handlers in C#: UIA calls them on its own threads, where PowerShell script blocks cannot run.
Add-Type -ReferencedAssemblies UIAutomationClient, UIAutomationTypes, WindowsBase -TypeDefinition @'
using System; using System.Collections.Generic; using System.Windows.Automation;
public static class Ev {
  public static List<string> Sel = new List<string>(); public static List<string> Focus = new List<string>();
  public static int Struct = 0; public static int Pid = 0; public static List<string> Said = new List<string>();
  public static void OnSaid(object s, AutomationEventArgs e) { var n = e as NotificationEventArgs; if (n != null) lock (Said) Said.Add(n.DisplayString); }
  public static void OnSel(object s, AutomationEventArgs e) { try { var n = ((AutomationElement)s).Current.Name; lock (Sel) Sel.Add(n); } catch { } }
  public static void OnStruct(object s, StructureChangedEventArgs e) { System.Threading.Interlocked.Increment(ref Struct); }
  public static List<string> Prop = new List<string>();
  public static void OnProp(object s, AutomationPropertyChangedEventArgs e) { try { var n = ((AutomationElement)s).Current.Name; lock (Prop) Prop.Add(n + ": " + e.NewValue); } catch { } }
  // Desktop-wide by nature: anything not from fm's process is dropped before it is read.
  public static void OnFocus(object s, AutomationFocusChangedEventArgs e) { try { var el = (AutomationElement)s; if (el.Current.ProcessId != Pid) return; var n = el.Current.Name; lock (Focus) Focus.Add(n); } catch { } }
}
'@
# The name a text field has for readers (.NET's old UIA client knows no EDIT and says "Pane"), and fm's window
# by its class: Process.MainWindowHandle sometimes names a helper window of fm's.
Add-Type -ReferencedAssemblies Accessibility -TypeDefinition @'
using System; using System.Runtime.InteropServices; using System.Text;
public static class Acc {
  delegate bool Each(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] static extern bool EnumWindows(Each f, IntPtr l);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassName(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
  public static IntPtr Window(int pid) { return Window(pid, "FmMainWindow"); }
  public static IntPtr Window(int pid, string cls) {
    for (int i = 0; i < 300; i++) {
      var found = IntPtr.Zero;
      EnumWindows((h, l) => { uint p; GetWindowThreadProcessId(h, out p); var c = new StringBuilder(64); GetClassName(h, c, 64);
        if (p == pid && c.ToString() == cls && IsWindowVisible(h)) found = h; return found == IntPtr.Zero; }, IntPtr.Zero);
      if (found != IntPtr.Zero) return found;
      System.Threading.Thread.Sleep(100);
    }
    throw new Exception("no window of fm");
  }
  [DllImport("oleacc.dll")] static extern int AccessibleObjectFromWindow(IntPtr h, uint id, ref Guid iid, [MarshalAs(UnmanagedType.Interface)] out Accessibility.IAccessible a);
  [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr a, int x, int y, int w, int hh, uint f);
  [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
  // A button of a dialog of Windows: the old client gives it no pattern to press it by.
  [DllImport("user32.dll")] static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
  public static void Press(int h) { PostMessage(new IntPtr(h), 0xF5, IntPtr.Zero, IntPtr.Zero); }
  public static string Name(IntPtr h) { var g = new Guid("618736E0-3C3D-11CF-810C-00AA00389B71"); Accessibility.IAccessible a; return AccessibleObjectFromWindow(h, 0xFFFFFFFC, ref g, out a) == 0 ? a.get_accName(0) : null; }
}
'@
$d = (Resolve-Path $Path).Path
$leaf = Split-Path $d -Leaf
$p = Start-Process $Exe -ArgumentList @("`"$d`"", '--new-instance', '--dev-view', $View, '--dev-group', $Group, '--dev-keys', 'ctrl+t,wait:300,pane') -PassThru
try {
  $hwnd = [Acc]::Window($p.Id)
  Start-Sleep -Milliseconds 800
  $A = [System.Windows.Automation.AutomationElement]
  $W = [System.Windows.Automation.TreeWalker]::RawViewWalker
  $root = $A::FromHandle($hwnd)
  $ok = 0; $bad = @()
  function Check($name, $cond) { if ($cond) { $script:ok++ } else { $script:bad += $name } }
  function Kids($e) { $v = @(); $c = $W.GetFirstChild($e); while ($c) { $v += $c; $c = $W.GetNextSibling($c) }; $v }

  "root: '$($root.Current.Name)' type=$($root.Current.ControlType.ProgrammaticName)"
  $top = Kids $root
  foreach ($t in $top) { "  $($t.Current.ControlType.ProgrammaticName) '$($t.Current.Name)' children=$((Kids $t).Count)" }
  $toolbar = $top | Where-Object { $_.Current.ControlType -eq [System.Windows.Automation.ControlType]::ToolBar } | Select-Object -First 1
  $list = $top | Where-Object { $_.Current.ControlType -eq [System.Windows.Automation.ControlType]::List -and $_.Current.Name -eq $leaf } | Select-Object -First 1
  $status = $top | Where-Object { $_.Current.ControlType -eq [System.Windows.Automation.ControlType]::StatusBar } | Select-Object -First 1
  Check 'toolbar' ($null -ne $toolbar); Check 'content list' ($null -ne $list); Check 'status' ($null -ne $status)
  "  buttons: " + ((Kids $toolbar | ForEach-Object { $_.Current.Name }) -join ', ')

  # 1. Names match the folder.
  $items = Kids $list | Where-Object { $_.Current.ControlType -eq [System.Windows.Automation.ControlType]::ListItem }
  $names = $items | ForEach-Object { $_.Current.Name }
  $disk = Get-ChildItem $d | ForEach-Object { $_.Name }
  Check 'names match' ((Compare-Object ($names | Sort-Object) ($disk | Sort-Object)) -eq $null)
  "  items: $($items.Count) (disk $($disk.Count)); first: $($names[0]); help: $($items[1].Current.HelpText)"
  # 2. Last item has no next sibling; first has no previous.
  Check 'last next null' ($null -eq $W.GetNextSibling($items[-1]))
  if ($Group -eq 'none') { Check 'first prev null' ($null -eq $W.GetPreviousSibling($items[0])) }
  Check 'parent of item is list' ($W.GetParent($items[0]) -eq $list)
  # Events scoped to fm's own window subtree.
  [Ev]::Pid = $p.Id
  $h = [Delegate]::CreateDelegate([System.Windows.Automation.AutomationEventHandler], [Ev].GetMethod('OnSel'))
  [System.Windows.Automation.Automation]::AddAutomationEventHandler([System.Windows.Automation.SelectionItemPattern]::ElementSelectedEvent, $list, [System.Windows.Automation.TreeScope]::Subtree, $h)
  $hs = [Delegate]::CreateDelegate([System.Windows.Automation.StructureChangedEventHandler], [Ev].GetMethod('OnStruct'))
  [System.Windows.Automation.Automation]::AddStructureChangedEventHandler($root, [System.Windows.Automation.TreeScope]::Subtree, $hs)
  $hf = [Delegate]::CreateDelegate([System.Windows.Automation.AutomationFocusChangedEventHandler], [Ev].GetMethod('OnFocus'))
  [System.Windows.Automation.Automation]::AddAutomationFocusChangedEventHandler($hf)
  # 3. Select -> IsSelected, status text follows.
  $target = $items[3]
  $sip = $target.GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern)
  $sip.Select(); Start-Sleep -Milliseconds 400
  Check 'is selected' ($sip.Current.IsSelected)
  $sp = $list.GetCurrentPattern([System.Windows.Automation.SelectionPattern]::Pattern)
  $selNames = $sp.Current.GetSelection() | ForEach-Object { $_.Current.Name }
  Check 'selection is the item' (@($selNames).Count -eq 1 -and $selNames -eq $target.Current.Name)
  "  status after select: $($status.Current.Name)"
  Check 'status says 1 selected' ($status.Current.Name -like 'Vybráno 1 z*')
  $sip2 = $items[5].GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern)
  $sip2.AddToSelection(); Start-Sleep -Milliseconds 300
  Check 'add to selection' ((@($sp.Current.GetSelection())).Count -eq 2)
  Start-Sleep -Milliseconds 300
  "  element-selected events: " + ([Ev]::Sel -join ' | ')
  Check 'element selected event' ([Ev]::Sel -contains $target.Current.Name)
  "  focus events from fm: " + ([Ev]::Focus -join ' | ')
  Check 'focus follows the selection' ([Ev]::Focus -contains $target.Current.Name)
  # 4. Bounding rect of a visible item lies inside the window.
  $wr = $root.Current.BoundingRectangle; $ir = $items[0].Current.BoundingRectangle
  Check 'item rect inside window' ($ir.Left -ge $wr.Left -and $ir.Right -le $wr.Right -and $ir.Top -ge $wr.Top -and $ir.Bottom -le $wr.Bottom -and $ir.Width -gt 0)
  # FromPoint at the item's centre returns that item.
  $pt = New-Object System.Windows.Point (($ir.Left + 40), (($ir.Top + $ir.Bottom) / 2))
  $hit = $A::FromPoint($pt)
  Check 'from point' ($hit.Current.Name -eq $items[0].Current.Name)
  # 5. Invoke a folder -> the window goes there; a held item from the old list is not available.
  $folder = $items | Where-Object { $_.Current.ItemType -like 'Složka*' } | Select-Object -First 1
  $held = $items[-1]; $heldName = $held.Current.Name
  $folderName = $folder.Current.Name
  $folder.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke(); Start-Sleep -Milliseconds 600
  "  title after invoke: '$($root.Current.Name)'"
  Check 'invoke opens folder' ($root.Current.Name -eq $folderName)
  "  structure events after navigation: $([Ev]::Struct)"
  Check 'structure changed on navigation' ([Ev]::Struct -gt 0)
  $gone = $false; $what = ''
  try { $what = "name='" + $held.Current.Name + "' rect=" + $held.Current.BoundingRectangle } catch { $gone = $true; $what = $_.Exception.GetType().Name }
  "  held after navigation: $what"
  try { $x = $W.GetNextSibling($held); "  held next sibling: " + $(if ($x) { $x.Current.Name } else { 'null' }) } catch { "  held next sibling: " + $_.Exception.GetType().Name }
  # The core turns a gone element into empty values: it must never answer as another file.
  Check 'held item reports nothing' ($gone -or $what -eq "name='' rect=")
  # 6. Back button (Invoke) returns; the held item is there again.
  $back = Kids $toolbar | Where-Object { $_.Current.Name -eq 'Zpět' }
  Check 'back enabled' ($back.Current.IsEnabled)
  $back.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke(); Start-Sleep -Milliseconds 600
  Check 'back returns' ($root.Current.Name -eq $leaf)
  $again = $false; try { $again = $held.Current.Name -eq $heldName } catch { }
  Check 'held item back' $again
  # 7. Sidebar places.
  $side = $top | Where-Object { $_.Current.Name -eq 'Postranní panel' -and $_.Current.ControlType -in [System.Windows.Automation.ControlType]::List, [System.Windows.Automation.ControlType]::Tree }
  "  places: " + ((Kids $side | Select-Object -First 6 | ForEach-Object { $_.Current.Name }) -join ', ')
  Check 'places' ((Kids $side).Count -ge 5)
  # 8. Focus: the focused element is an item of the list.
  # 8b. Tabs, headers, path, preview pane, groups.
  $CT = [System.Windows.Automation.ControlType]
  $Sel = [System.Windows.Automation.SelectionItemPattern]::Pattern; $Inv = [System.Windows.Automation.InvokePattern]::Pattern
  $top = Kids $root
  function Bar($type, $name) { $top | Where-Object { $_.Current.ControlType -eq $type -and $_.Current.Name -like $name } | Select-Object -First 1 }
  $tabs = @(Kids (Bar $CT::Tab 'Karty'))
  "  tabs: " + (($tabs | ForEach-Object { "$($_.Current.ControlType.ProgrammaticName) '$($_.Current.Name)'" }) -join ', ')
  Check 'two tabs and the new tab button' ($tabs.Count -eq 3 -and $tabs[2].Current.Name -eq 'Nová karta')
  Check 'second tab picked' (-not $tabs[0].GetCurrentPattern($Sel).Current.IsSelected -and $tabs[1].GetCurrentPattern($Sel).Current.IsSelected)
  $tabs[0].GetCurrentPattern($Sel).Select(); Start-Sleep -Milliseconds 400
  Check 'select switches the tab' ($tabs[0].GetCurrentPattern($Sel).Current.IsSelected)
  $views = Kids $toolbar | Where-Object { $_.Current.ControlType -eq $CT::RadioButton -and $_.GetCurrentPattern($Sel).Current.IsSelected }
  if ($View -ne 'tiles') { Check 'one view picked' (@($views).Count -eq 1) }
  if ($View -eq 'list') {
    $size = Kids (Bar $CT::Header 'Záhlaví sloupců') | Where-Object { $_.Current.Name -like 'Velikost*' }
    $size.GetCurrentPattern($Inv).Invoke(); Start-Sleep -Milliseconds 400
    $before = $size.Current.Name
    $size.GetCurrentPattern($Inv).Invoke(); Start-Sleep -Milliseconds 400
    "  header: '$before' -> '$($size.Current.Name)'"
    Check 'header says the order' ($before -like 'Velikost, seřazeno *' -and $size.Current.Name -like 'Velikost, seřazeno *' -and $before -ne $size.Current.Name)
  }
  $crumbs = @(Kids (Bar $CT::ToolBar 'Cesta') | ForEach-Object { $_.Current.Name })
  "  path: " + ($crumbs -join ' > ')
  Check 'path ends with the folder' ($crumbs[-1] -eq 'Upravit cestu' -and $crumbs[-2] -eq $leaf -and $crumbs[-3] -like 'Podsložky: *')
  $pane = Bar $CT::Pane 'Náhled*'
  "  pane: '$($pane.Current.Name)'"
  Check 'preview pane' ($null -ne $pane)
  if ($Group -ne 'none') {
    $g = @(Kids $list | Where-Object { $_.Current.ControlType -eq $CT::Group })
    "  groups: " + (($g | ForEach-Object { $_.Current.Name }) -join ' | ')
    Check 'group headers' (@($g).Count -gt 0 -and $g[0].Current.Name -match ', \d+ polož')
    # A folded group: its items are gone from the tree, the numbers of the others follow.
    $all = @(Kids $list | Where-Object { $_.Current.ControlType -eq $CT::ListItem })
    $fold = $g[0].GetCurrentPattern([System.Windows.Automation.ExpandCollapsePattern]::Pattern)
    $inside = [int]([regex]::Match($g[0].Current.Name, ', (\d+) ').Groups[1].Value)
    $fold.Collapse(); Start-Sleep -Milliseconds 300
    $left = @(Kids $list | Where-Object { $_.Current.ControlType -eq $CT::ListItem })
    Check 'folded items leave' ($fold.Current.ExpandCollapseState -eq 'Collapsed' -and $left.Count -eq $all.Count - $inside)
    if ($left.Count) { Check 'position without the folded' ($left[0].GetCurrentPropertyValue($A::PositionInSetProperty) -eq 1 -and $left[0].GetCurrentPropertyValue($A::SizeOfSetProperty) -eq $left.Count) }
    $fold.Expand(); Start-Sleep -Milliseconds 300
    Check 'unfolded items return' ($fold.Current.ExpandCollapseState -eq 'Expanded' -and @(Kids $list | Where-Object { $_.Current.ControlType -eq $CT::ListItem }).Count -eq $all.Count)
  }
  if ($View -eq 'icons') {
    $sl = Kids $status; $rv = $sl.GetCurrentPattern([System.Windows.Automation.RangeValuePattern]::Pattern)
    $rv.SetValue(96); Start-Sleep -Milliseconds 300
    Check 'icon size slider' ($rv.Current.Value -eq 96)
  }
  # 9. Keyboard focus outside the list, and scrolling.
  $place = (Kids $side)[2]; $place.SetFocus(); Start-Sleep -Milliseconds 300
  Check 'focus in the sidebar' ($place.Current.HasKeyboardFocus -and [Ev]::Focus -contains $place.Current.Name)
  $views0 = Kids $toolbar | Where-Object { $_.Current.Name -eq 'Další akce' }
  $views0.SetFocus(); Start-Sleep -Milliseconds 300
  Check 'focus on the toolbar' ($views0.Current.HasKeyboardFocus -and -not $place.Current.HasKeyboardFocus)
  $Scroll = [System.Windows.Automation.ScrollPattern]::Pattern
  # fm's own test window, narrow enough to fold the views.
  $k = [Acc]::GetDpiForWindow($hwnd) / 96
  [void][Acc]::SetWindowPos($hwnd, [IntPtr]::Zero, 0, 0, 520 * $k, 340 * $k, 0x16); Start-Sleep -Milliseconds 400
  $names = @(Kids $toolbar | ForEach-Object { $_.Current.Name })
  "  small toolbar: " + ($names -join ', ')
  Check 'folded toolbar' ($names -contains 'Zobrazení a řazení' -and $names -notcontains 'Galerie' -and $names -contains 'Hledat')
  1..8 | ForEach-Object { (Kids (Bar $CT::Tab 'Karty'))[-1].GetCurrentPattern($Inv).Invoke(); Start-Sleep -Milliseconds 120 }
  $tabs = @(Kids (Bar $CT::Tab 'Karty'))
  Check 'list of tabs' ($tabs[-2].Current.Name -eq 'Seznam karet' -and $tabs[-1].Current.Name -eq 'Nová karta' -and $tabs[0].Current.IsOffscreen)
  $list = Kids $root | Where-Object { $_.Current.ControlType -eq $CT::List -and $_.Current.Name -eq $leaf } | Select-Object -First 1
  $sp = $list.GetCurrentPattern($Scroll)
  if ($sp.Current.VerticallyScrollable) { $sp.SetScrollPercent(-1, 100) } else { $sp.SetScrollPercent(100, -1) }
  Start-Sleep -Milliseconds 300
  "  scroll: $($sp.Current.HorizontalScrollPercent) $($sp.Current.VerticalScrollPercent)"
  Check 'scrolled to the end' ([Math]::Max($sp.Current.VerticalScrollPercent, $sp.Current.HorizontalScrollPercent) -gt 99)
  # The path as text: a field of its own with a name, and the list under it while there is one.
  (Kids (Bar $CT::ToolBar 'Cesta'))[-1].GetCurrentPattern($Inv).Invoke(); Start-Sleep -Milliseconds 400
  $edits = @(Kids $root | Where-Object { $_.Current.ClassName -eq 'Edit' } | ForEach-Object { [Acc]::Name($_.Current.NativeWindowHandle) })
  "  fields: " + ($edits -join ', ')
  Check 'path field' ($edits -contains 'Cesta')
  [System.Windows.Automation.Automation]::RemoveAllEventHandlers()

  # 10. What only some places and commands show, each in a window of its own.
  function Other($devArgs, $test) {
    $q = Start-Process $Exe -ArgumentList (@("`"$d`"", '--new-instance') + ($devArgs | ForEach-Object { "`"$_`"" })) -PassThru
    try {
      $h = [Acc]::Window($q.Id)
      Start-Sleep -Milliseconds 1500
      & $test $A::FromHandle($h)
    } finally { if (-not $q.HasExited) { Stop-Process -Id $q.Id -Force } }
  }
  function Named($r, $type, $name) { Kids $r | Where-Object { $_.Current.ControlType -eq $type -and $_.Current.Name -like $name } | Select-Object -First 1 }
  Other @('--dev-search', 'txt') {
    param($r)
    $pills = @(Kids (Named $r $CT::Group 'Kde hledat')); $t = ($pills | ForEach-Object { "$($_.Current.ControlType.ProgrammaticName.Substring(12)) '$($_.Current.Name)'" }) -join ', '
    "  search places: $t"
    Check 'search places' ($pills[0].Current.Name -eq 'Hledat: Tento počítač' -and $pills[-1].Current.Name -eq 'Filtr' -and $pills[-1].Current.ControlType -eq $CT::Button)
    Check 'one search place picked' (@($pills | Where-Object { $_.Current.ControlType -eq $CT::RadioButton -and $_.GetCurrentPattern($Sel).Current.IsSelected }).Count -eq 1)
  }
  if ($Bin) { Other @('--dev-keys', 'go:bin,wait:300') {
    param($r)
    $b = @(Kids (Named $r $CT::Group 'Místo') | ForEach-Object { $_.Current.Name })
    "  place bar: " + ($b -join ', ')
    Check 'place bar of the bin' ($b -contains 'Vysypat koš')
  } }
  Other @('--dev-usage') {
    param($r)
    $bar = Named $r $CT::Group 'Co zabírá místo'; $b = @(Kids $bar)
    "  overview bar: " + (($b | ForEach-Object { "$($_.Current.ControlType.ProgrammaticName.Substring(12)) '$($_.Current.Name)'" }) -join ', ')
    Check 'overview pills' ($b.Count -ge 2 -and $b[0].GetCurrentPattern($Sel).Current.IsSelected -and -not $b[1].GetCurrentPattern($Sel).Current.IsSelected)
    $l = Named $r $CT::List "*$leaf*"; $rows = @(Kids $l | Where-Object { $_.Current.ControlType -eq $CT::ListItem })
    "  overview rows: " + (($rows | Select-Object -First 3 | ForEach-Object { "$($_.Current.Name): $($_.Current.HelpText)" }) -join ' | ')
    Check 'overview says the shares' ($rows.Count -gt 0 -and $rows[0].Current.HelpText -match ', podíl ')
    $b[1].GetCurrentPattern($Sel).Select(); Start-Sleep -Milliseconds 600
    $b = @(Kids (Named $r $CT::Group 'Co zabírá místo'))
    Check 'second pill picked' ($b[1].GetCurrentPattern($Sel).Current.IsSelected -and -not $b[0].GetCurrentPattern($Sel).Current.IsSelected)
  }
  Other @('--dev-palette', 'obnovit') {
    param($r)
    $c = @(Kids (Named $r $CT::List 'Příkazy'))
    Check 'palette' ($c[0].Current.Name -eq 'Aktualizovat' -and $c[0].GetCurrentPattern($Sel).Current.IsSelected)
  }
  Other @('--dev-keys', "ctrl+l,wait:200,text:$d\,wait:600") {
    param($r)
    $c = @(Kids (Named $r $CT::List 'Návrhy') | ForEach-Object { $_.Current.Name })
    "  suggestions: " + ($c -join ', ')
    Check 'suggestions' ($c.Count -gt 0 -and $c[-1] -like "$d\*")
  }
  Other @('--dev-keys', 'selall,batch:Add,wait:200') {
    param($r)
    $c = @(Kids (Named $r $CT::Group 'Hromadné*') | Where-Object { $_.Current.ControlType -eq $CT::RadioButton -and $_.GetCurrentPattern($Sel).Current.IsSelected } | ForEach-Object { $_.Current.Name })
    "  batch: " + ($c -join ', ')
    Check 'batch rename' ($c.Count -eq 2 -and $c[1] -eq 'Za název')
  }
  Other @('--dev-keys', 'progress:run:42,progress:pause,wait:600') {
    param($r)
    $Fold = [System.Windows.Automation.ExpandCollapsePattern]::Pattern
    $strip = Kids (Named $r $CT::StatusBar '*') | Where-Object { $_.Current.ControlType -eq $CT::Button } | Select-Object -First 1
    "  progress: '$($strip.Current.Name)' $($strip.GetCurrentPattern($Fold).Current.ExpandCollapseState)"
    Check 'progress strip' ($strip.Current.Name -match '^Průběh operací: 42\s%, 2\soperace$' -and $strip.GetCurrentPattern($Fold).Current.ExpandCollapseState -eq 'Collapsed')
    $strip.GetCurrentPattern($Fold).Expand(); Start-Sleep -Milliseconds 500
    $c = @(Kids (Named $r $CT::Group 'Průběh operací'))
    "  panel: " + (($c | ForEach-Object { "$($_.Current.ControlType.ProgrammaticName.Substring(12)) '$($_.Current.Name)'" }) -join ', ')
    Check 'panel is open' ($c.Count -eq 6 -and $strip.GetCurrentPattern($Fold).Current.ExpandCollapseState -eq 'Expanded')
    $v = $c[0].GetCurrentPattern([System.Windows.Automation.RangeValuePattern]::Pattern).Current
    Check 'operation as a progress bar' ($c[0].Current.ControlType -eq $CT::ProgressBar -and $v.Value -eq 42 -and $v.IsReadOnly -and $c[0].Current.Name -eq 'Kopírování 312 položek do složky Záloha' -and $c[0].Current.HelpText -match '^7[.,]1\s?GB z\s17[.,]0\s?GB')
    $c[1].GetCurrentPattern($Inv).Invoke(); Start-Sleep -Milliseconds 500
    $c = @(Kids (Named $r $CT::Group 'Průběh operací'))
    Check 'pause from a reader' ($c[1].Current.Name -eq 'Pokračovat: Kopírování 312 položek' -and $c[0].Current.HelpText -like 'Pozastaveno*')
    $strip.GetCurrentPattern($Fold).Collapse(); Start-Sleep -Milliseconds 500
    Check 'panel is closed' ($null -eq (Named $r $CT::Group 'Průběh operací'))
  }
  Other @('--dev-keys', 'size:1100:700,wait:300,shelve:1,wait:300') {
    param($r)
    $bar = Named $r $CT::Group 'Polička: *'; $c = @(Kids $bar)
    "  shelf: '$($bar.Current.Name)' " + (($c | ForEach-Object { "$($_.Current.ControlType.ProgrammaticName.Substring(12)) '$($_.Current.Name)'" }) -join ', ')
    Check 'shelf with its buttons' ($bar.Current.Name -match '^Polička: 1 položka, .' -and ($c.Current.Name -join ',') -eq 'Zobrazit poličku,Kopírovat sem,Přesunout sem,Další možnosti poličky,Vyprázdnit poličku' -and $c[1].Current.IsEnabled)
    $c[0].GetCurrentPattern($Inv).Invoke(); Start-Sleep -Milliseconds 800
    $l = Named $r $CT::List 'Polička'; $rows = @(Kids $l | Where-Object { $_.Current.ControlType -eq $CT::ListItem })
    Check 'the shelf opens' ($rows.Count -eq 1)
    Check 'nowhere to copy to' (-not $c[1].Current.IsEnabled -and -not $c[2].Current.IsEnabled)
    $c[3].SetFocus(); Start-Sleep -Milliseconds 300
    Check 'focus in the shelf bar' ($c[3].Current.HasKeyboardFocus)
    $c[4].GetCurrentPattern($Inv).Invoke(); Start-Sleep -Milliseconds 800
    Check 'an empty shelf has no bar' ($null -eq (Named $r $CT::Group 'Polička: *'))
  }
  # 11. Two panes: this folder on the left, the one inside it on the right and in use.
  Other @('--dev-keys', "size:1100:700,wait:300,edit:ctrl+shift+d,wait:500,go:$d\$folderName,wait:3000") {
    param($r)
    $two = @(Kids $r | Where-Object { $_.Current.Name -like '* panel: *' })
    "  panes: " + (($two | ForEach-Object { "'$($_.Current.Name)' $(@(Kids $_).Count)" }) -join ', ')
    Check 'both lists' ($two.Count -eq 2 -and $two[0].Current.Name -eq "Levý panel: $leaf" -and $two[1].Current.Name -eq "Pravý panel: $folderName" -and $r.Current.Name -eq $folderName)
    Check 'a bar for each' (@(Kids $r | Where-Object { $_.Current.ControlType -eq $CT::StatusBar }).Count -eq 2)
    $line = Named $r $CT::Separator 'Hranice panelů'
    $rv = $line.GetCurrentPattern([System.Windows.Automation.RangeValuePattern]::Pattern)
    $rv.SetValue(40); Start-Sleep -Milliseconds 400
    "  line: $($rv.Current.Value) % of $($rv.Current.Minimum) to $($rv.Current.Maximum)"
    Check 'the line can be set' ($rv.Current.Value -eq 40 -and $rv.Current.Minimum -gt 0)
    $it = @(Kids $two[0])[2]; $b = $it.Current.BoundingRectangle; $l = $two[0].Current.BoundingRectangle
    Check 'item in its own pane' ($b.Left -ge $l.Left -and $b.Right -le $l.Right -and $l.Right -le $two[1].Current.BoundingRectangle.Left)
    $at = $A::FromPoint((New-Object System.Windows.Point (($b.Left + 40), (($b.Top + $b.Bottom) / 2))))
    Check 'from point in the other pane' ($at -eq $it -and $W.GetParent($at) -eq $two[0])
    Check 'the other pane has no focus' (-not $it.Current.HasKeyboardFocus)
    $s = $it.GetCurrentPattern($Sel); $s.Select(); Start-Sleep -Milliseconds 400
    Check 'select goes to its pane' ($s.Current.IsSelected -and $r.Current.Name -eq $leaf -and $two[1].Current.Name -eq "Pravý panel: $folderName")
    $x = @(Kids $r | Where-Object { $_.Current.ControlType -eq $CT::StatusBar } | ForEach-Object { Kids $_ })
    Check 'close buttons' ($x.Count -eq 2 -and $x[1].Current.Name -eq 'Zavřít panel')
    $x[1].GetCurrentPattern($Inv).Invoke(); Start-Sleep -Milliseconds 400
    Check 'one pane is as before' (@(Kids $r | Where-Object { $_.Current.Name -like '* panel: *' }).Count -eq 0 -and $null -ne (Named $r $CT::List $leaf) -and $null -eq (Named $r $CT::Separator 'Hranice panelů'))
  }
  # 12. With two panes the strip of file operations is there once, in the right one's bar, also while the left one is
  # in use, and pressing it does not change which one is. What takes up space is in each pane on its own.
  Other @('--dev-keys', "size:1100:700,wait:300,edit:ctrl+shift+d,wait:500,go:$d\$folderName,wait:1000,overview,progress:run:42,wait:2500") {
    param($r)
    $Fold = [System.Windows.Automation.ExpandCollapsePattern]::Pattern
    $two = @(Kids $r | Where-Object { $_.Current.Name -like '* panel: *' })
    "  overview beside a folder: " + (($two | ForEach-Object { "'$($_.Current.Name)'" }) -join ', ')
    Check 'overview in one pane' ($two.Count -eq 2 -and $two[0].Current.Name -eq "Levý panel: $leaf" -and $two[1].Current.Name -ne "Pravý panel: $folderName" -and $null -ne (Named $r $CT::Group 'Co zabírá místo'))
    $it = @(Kids $two[0])[2]; $it.GetCurrentPattern($Sel).Select(); Start-Sleep -Milliseconds 400
    $bars = @(Kids $r | Where-Object { $_.Current.ControlType -eq $CT::StatusBar })
    $strips = @(foreach ($b in $bars) { ,@(Kids $b | Where-Object { $_.Current.Name -like 'Průběh operací: *' }) })
    "  strips: $($strips[0].Count) left, $($strips[1].Count) right; title '$($r.Current.Name)'"
    Check 'one strip, on the right' ($bars.Count -eq 2 -and $strips[0].Count -eq 0 -and $strips[1].Count -eq 1)
    $strip = $strips[1][0]; $b = $strip.Current.BoundingRectangle
    Check 'strip can have the keyboard' $strip.Current.IsKeyboardFocusable
    Check 'strip from point' ($A::FromPoint((New-Object System.Windows.Point (($b.Left + 20), (($b.Top + $b.Bottom) / 2)))) -eq $strip)
    $strip.GetCurrentPattern($Fold).Expand(); Start-Sleep -Milliseconds 500
    Check 'the left pane stays in use' ($r.Current.Name -eq $leaf -and $null -ne (Named $r $CT::Group 'Průběh operací'))
  }
  # 13. Quick Look and the preview pane over the same text file: what it says can be read and scrolled, its links and
  # buttons can be used. A debug build shows a document with a link in it (FM_FAKE_DOC), a release build the text itself.
  $text = Get-ChildItem $d -Filter *.txt | Where-Object { $_.Length -gt 0 -and $_.Name -notmatch ',' } | Select-Object -First 1
  if ($text) { $env:FM_FAKE_DOC = '1'; $env:FM_FAKE_OPEN = '1'; Other @('--dev-keys', "size:1100:700,name:$($text.Name),pane,wait:500,ql,wait:500") {
    param($r)
    $Val = [System.Windows.Automation.ValuePattern]::Pattern
    $ql = $A::FromHandle([Acc]::Window($r.Current.ProcessId, 'FmQuickLook')); Start-Sleep -Milliseconds 800
    function Say($v) { ($v | ForEach-Object { "$($_.Current.ControlType.ProgrammaticName.Substring(12)) '$($_.Current.Name)'" }) -join ', ' }
    $c = @(Kids $ql)
    "  quick look: '$($ql.Current.Name)': $(Say $c)"
    Check 'quick look says the file' ($ql.Current.Name -like "$($text.Name), * z *, *")
    $doc = Named $ql $CT::Document 'Obsah souboru'; $v = $doc.GetCurrentPattern($Val).Current
    Check 'its text can be read' ($v.IsReadOnly -and $v.Value.Length -gt 0)
    $open = $c[-1]; $b = $open.Current.BoundingRectangle
    Check 'open button' ($open.Current.Name -eq 'Otevřít' -and $open.Current.AcceleratorKey -eq 'Enter' -and [bool]$open.GetCurrentPattern($Inv))
    Check 'open button from point' ($A::FromPoint((New-Object System.Windows.Point (($b.Left + 20), (($b.Top + $b.Bottom) / 2)))) -eq $open)
    $open.SetFocus(); Start-Sleep -Milliseconds 300
    Check 'focus in quick look' $open.Current.HasKeyboardFocus
    $link = Named $ql $CT::Hyperlink '*'
    $pane = Named $r $CT::Pane 'Náhled*'; $inside = @(Kids $pane)
    "  pane: '$($pane.Current.Name)': $(Say $inside)"
    Check 'the pane has the content too' ($inside[0].Current.Name -eq 'Obsah souboru' -and $inside[0].GetCurrentPattern($Val).Current.Value.Length -gt 0 -and $W.GetParent($inside[0]) -eq $pane)
    if ($link) {
      Check 'link with its address' ($link.Current.Name -eq 'odkazem na návod' -and $link.GetCurrentPattern($Val).Current.Value -eq 'https://example.test/navod')
      $link.GetCurrentPattern($Inv).Invoke(); Start-Sleep -Milliseconds 300
      Check 'link in the pane' ($inside[1].Current.Name -eq $link.Current.Name)
      $inside[1].SetFocus(); Start-Sleep -Milliseconds 300
      Check 'focus in the pane' ($inside[1].Current.HasKeyboardFocus -and -not $inside[0].Current.HasKeyboardFocus)
      foreach ($e in $doc, $inside[0]) {
        $sp = $e.GetCurrentPattern($Scroll); $sp.SetScrollPercent(-1, 100); Start-Sleep -Milliseconds 400
        "  scroll: $([Math]::Round($sp.Current.VerticalScrollPercent)) %, $([Math]::Round($sp.Current.VerticalViewSize)) % in view"
        Check 'content scrolled to its end' ($sp.Current.VerticalScrollPercent -gt 99 -and $e.GetCurrentPattern($Val).Current.Value -notlike 'Zpráva*')
      }
      $gone = $false; try { $gone = -not $link.Current.Name } catch { $gone = $true }
      Check 'a link out of view is gone' $gone
    }
  }; $env:FM_FAKE_DOC = $env:FM_FAKE_OPEN = $null }
  # 14. A Markdown file in Quick Look: only a web address is a link, „Prostý text“ switches to the source and back.
  # A folder in it: its items are the text of the document.
  $md = Get-ChildItem $d -Filter *.md | Where-Object { (Get-Content $_.FullName -Raw) -match '\]\(https://' } | Select-Object -First 1
  if ($md) { Other @('--dev-keys', "size:1100:700,name:$($md.Name),ql,wait:500") {
    param($r)
    $Val = [System.Windows.Automation.ValuePattern]::Pattern; $Tog = [System.Windows.Automation.TogglePattern]::Pattern
    $ql = $A::FromHandle([Acc]::Window($r.Current.ProcessId, 'FmQuickLook')); Start-Sleep -Milliseconds 800
    $links = @(Kids $ql | Where-Object { $_.Current.ControlType -eq $CT::Hyperlink })
    "  markdown links: " + (($links | ForEach-Object { "'$($_.Current.Name)' $($_.GetCurrentPattern($Val).Current.Value)" }) -join ', ')
    Check 'markdown links lead to the web' ($links.Count -gt 0 -and @($links | Where-Object { $_.GetCurrentPattern($Val).Current.Value -notmatch '^(https?://|mailto:)' }).Count -eq 0)
    $plain = Named $ql $CT::Button 'Prostý text'; $text = { (Named $ql $CT::Document 'Obsah souboru').GetCurrentPattern($Val).Current.Value }
    $before = & $text; $off = "$($plain.GetCurrentPattern($Tog).Current.ToggleState)"
    $plain.GetCurrentPattern($Tog).Toggle(); Start-Sleep -Milliseconds 800
    $source = & $text; $on = "$($plain.GetCurrentPattern($Tog).Current.ToggleState)"
    Check 'plain text shows the source' ($off -eq 'Off' -and $on -eq 'On' -and $before -notmatch '\]\(https://' -and $source -match '\]\(https://' -and -not (Named $ql $CT::Hyperlink '*'))
    $plain.GetCurrentPattern($Tog).Toggle(); Start-Sleep -Milliseconds 800
    Check 'and back' ((& $text) -eq $before)
  } }
  $sub = Get-ChildItem $d -Directory | Where-Object { @(Get-ChildItem $_.FullName).Count -gt 0 } | Select-Object -First 1
  if ($sub) { Other @('--dev-keys', "size:1100:700,name:$($sub.Name),ql,wait:500") {
    param($r)
    $ql = $A::FromHandle([Acc]::Window($r.Current.ProcessId, 'FmQuickLook')); Start-Sleep -Milliseconds 800
    $t = (Named $ql $CT::Document 'Obsah souboru').GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern).Current.Value
    "  folder in quick look: $(($t -split '\r?\n' | Select-Object -First 3) -join ' / ')"
    Check 'a folder says its items' ($t -like "*$((Get-ChildItem $sub.FullName | Sort-Object PSIsContainer -Descending | Select-Object -First 1).Name)*")
  } }
  # 15. A sound in Quick Look and in the pane: its controls have names, can be pressed and set. (Silent, as every run with a
  # --dev- flag is.) What cannot be played is announced.
  $all = $d; $d = Join-Path $env:TEMP "fm-uia-$PID"; New-Item -ItemType Directory $d | Out-Null
  try {
    $n = 60 * 16000; $b = New-Object System.IO.BinaryWriter ([IO.File]::Create("$d\a.wav"))
    $b.Write([Text.Encoding]::ASCII.GetBytes('RIFF')); $b.Write([int](36 + $n)); $b.Write([Text.Encoding]::ASCII.GetBytes('WAVEfmt ')); $b.Write([int]16)
    foreach ($v in 1, 1) { $b.Write([int16]$v) }; foreach ($v in 8000, 16000) { $b.Write([int]$v) }; foreach ($v in 2, 16) { $b.Write([int16]$v) }
    $b.Write([Text.Encoding]::ASCII.GetBytes('data')); $b.Write([int]$n); $b.Write((New-Object byte[] $n)); $b.Close()
    [IO.File]::WriteAllText("$d\b.mp4", 'This is no video.')
    $Tog = [System.Windows.Automation.TogglePattern]::Pattern; $Rng = [System.Windows.Automation.RangeValuePattern]::Pattern
    # Until it is there: starting the player takes a moment.
    function Wait($r, $name) { for ($i = 0; $i -lt 600; $i++) { $e = Kids $r | Where-Object { $_.Current.Name -like $name } | Select-Object -First 1; if ($e) { return $e }; Start-Sleep -Milliseconds 100 }; throw "no $name" }
    function Sounds($where, $r, $key) {
      $seek = Wait $r 'Pozice'; $c = @(Kids $r | Where-Object { $_.Current.Name -match '^(Přehrát|Pozastavit|Pozice|Ztlumit|Zapnout zvuk|Hlasitost)' })
      "  ${where}: " + (($c | ForEach-Object { "$($_.Current.ControlType.ProgrammaticName.Substring(12)) '$($_.Current.Name)' $($_.Current.AcceleratorKey)" }) -join ', ')
      $play = $c[0]; Check "$where plays" ($play.Current.Name -eq 'Pozastavit' -and $play.Current.AcceleratorKey -eq $key)
      $play.GetCurrentPattern($Inv).Invoke(); $null = Wait $r 'Přehrát'
      $v = $seek.GetCurrentPattern($Rng); $v.SetValue(30); for ($i = 0; $i -lt 100 -and [Math]::Abs($v.Current.Value - 30) -ge 0.1; $i++) { Start-Sleep -Milliseconds 100 }
      Check "$where position" ($v.Current.Maximum -eq 60 -and $v.Current.LargeChange -gt 0 -and [Math]::Abs($v.Current.Value - 30) -lt 0.1)
      $mute = Kids $r | Where-Object { $_.Current.Name -eq 'Ztlumit' }; $t = $mute.GetCurrentPattern($Tog); $was = $t.Current.ToggleState
      $t.Toggle(); $null = Wait $r 'Zapnout zvuk'
      Check "$where mute" ($was -eq 'Off' -and $t.Current.ToggleState -eq 'On')
      $t.Toggle()
    }
    Other @('--dev-keys', 'size:1100:700,sel:0,pane,wait:500,ql') {
      param($r)
      $ql = $A::FromHandle([Acc]::Window($r.Current.ProcessId, 'FmQuickLook'))
      Sounds 'quick look' $ql 'K'
      $v = (Wait $ql 'Hlasitost').GetCurrentPattern($Rng); $v.SetValue(40); for ($i = 0; $i -lt 100 -and $v.Current.Value -ne 40; $i++) { Start-Sleep -Milliseconds 100 }
      Check 'volume' ($v.Current.Maximum -eq 100 -and $v.Current.Value -eq 40)
      $ql.GetCurrentPattern([System.Windows.Automation.WindowPattern]::Pattern).Close()
      $pane = Named $r $CT::Pane 'Náhled*'; (Wait $pane 'Přehrát').GetCurrentPattern($Inv).Invoke(); Sounds 'pane' $pane ''
      [System.Windows.Automation.Automation]::AddAutomationEventHandler([System.Windows.Automation.AutomationElement]::NotificationEvent, $r, [System.Windows.Automation.TreeScope]::Subtree, [Delegate]::CreateDelegate([System.Windows.Automation.AutomationEventHandler], [Ev].GetMethod('OnSaid')))
      (Kids (Named $r $CT::List (Split-Path $d -Leaf)) | Where-Object { $_.Current.Name -eq 'b.mp4' }).GetCurrentPattern($Sel).Select()
      (Wait (Wait $r 'Náhled: b*') 'Přehrát').GetCurrentPattern($Inv).Invoke()
      $null = Wait $r 'Náhled: b*přehrát neumí*'
      for ($i = 0; $i -lt 300 -and [Ev]::Said.Count -eq 0; $i++) { Start-Sleep -Milliseconds 100 }
      "  said: $([Ev]::Said -join ' | '); pane: '$((Named $r $CT::Pane 'Náhled*').Current.Name)'"
      Check 'a failure is announced' ([bool]([Ev]::Said -like '*přehrát neumí*'))
    }
  } finally { Remove-Item -Recurse -Force $d; $d = $all }
  # 16. Duplicates: a row says what is suggested and is ticked by its Toggle pattern, the last copy never; the buttons
  # follow. (Nothing goes into the Bin here.)
  $all = $d; $d = Join-Path $env:TEMP "fm-uia-dups-$PID"; New-Item -ItemType Directory "$d\zaloha" | Out-Null
  try {
    foreach ($n in 'foto.txt', 'zaloha\foto.txt', 'foto (1).txt') { [IO.File]::WriteAllText("$d\$n", 'the same in all of them') }
    $Tog = [System.Windows.Automation.TogglePattern]::Pattern
    Other @('--dev-keys', 'size:1100:700,wait:5000,dups') {
      param($r)
      function Rows { Kids (Wait $r 'Duplicity: *') | Where-Object { $_.Current.ControlType -eq $CT::ListItem } }
      [Ev]::Said.Clear()
      [System.Windows.Automation.Automation]::AddAutomationEventHandler([System.Windows.Automation.AutomationElement]::NotificationEvent, $r, [System.Windows.Automation.TreeScope]::Subtree, [Delegate]::CreateDelegate([System.Windows.Automation.AutomationEventHandler], [Ev].GetMethod('OnSaid')))
      for ($i = 0; $i -lt 600 -and [Ev]::Said.Count -eq 0; $i++) { Start-Sleep -Milliseconds 100 }
      Start-Sleep -Milliseconds 1500
      "  said at the end: $([Ev]::Said -join ' | ')"
      Check 'the end is said once' (@([Ev]::Said | Where-Object { $_ -like 'Duplicity ve složce*: 1 skupina, lze uvolnit *' }).Count -eq 1)
      $rows = @(Rows)
      "  duplicates: " + (($rows | ForEach-Object { "$($_.Current.Name) [$($_.GetCurrentPattern($Tog).Current.ToggleState)] $($_.Current.HelpText)" }) -join ' | ')
      Check 'duplicates' ($rows.Count -eq 3 -and $rows[0].Current.HelpText -like 'Ponechat: původní název, *')
      foreach ($k in 1, 2) { $rows[$k].GetCurrentPattern($Tog).Toggle(); Start-Sleep -Milliseconds 400 }
      Check 'a row is ticked' ("$($rows[1].GetCurrentPattern($Tog).Current.ToggleState)" -eq 'On' -and $rows[1].Current.HelpText -like 'označeno do koše, *')
      $rows[0].GetCurrentPattern($Tog).Toggle(); Start-Sleep -Milliseconds 400
      Check 'the last copy is not' ("$($rows[0].GetCurrentPattern($Tog).Current.ToggleState)" -eq 'Off' -and [bool]([Ev]::Said -like 'Aspoň jedna kopie*'))
      $b = @(Kids (Named $r $CT::Group 'Duplicity'))
      "  its bar: " + (($b | ForEach-Object { "'$($_.Current.Name)' $($_.Current.IsEnabled)" }) -join ', ')
      Check 'its bar' ($b[0].Current.Name -eq 'Zrušit označení' -and $b[1].Current.Name -like 'Přesunout do koše (2, *' -and $b[1].Current.IsEnabled)
      $b[0].GetCurrentPattern($Inv).Invoke(); Start-Sleep -Milliseconds 400
      $b = @(Kids (Named $r $CT::Group 'Duplicity'))
      Check 'and unticked' ($b[0].Current.Name -eq 'Označit navržené' -and -not $b[1].Current.IsEnabled)
    }
  } finally { Remove-Item -Recurse -Force $d; $d = $all }
  # 17. „Domů“: a list with its groups, and a drive says its free space. (Names and paths are not written out.)
  Other @('--dev-keys', 'size:1100:700,edit:alt+home,wait:800') {
    param($r)
    $l = Named $r $CT::List 'Domů'; $all = @(Kids $l)
    $g = @($all | Where-Object { $_.Current.ControlType -eq $CT::Group } | ForEach-Object { $_.Current.Name })
    $drive = @($all | Where-Object { $_.Current.ControlType -eq $CT::ListItem -and $_.Current.HelpText -match 'Volné: .+ z ' })
    "  home: $($g -join ' | '); drives with free space: $($drive.Count), the first: $($drive[0].Current.HelpText)"
    Check 'home page groups' ($g.Count -ge 2 -and $g[0] -match '^Složky, \d+ polož' -and $g[1] -match '^Jednotky, \d+ polož')
    Check 'a drive says its free space' ($drive.Count -gt 0)
    $all[1].GetCurrentPattern($Sel).Select()
    Check 'a row of the home page is selected' ($all[1].GetCurrentPattern($Sel).Current.IsSelected)
  }
  # 18. Two compared panes: the bar of each says what was found and its buttons can be pressed, a row says its mark with
  # the side, the end of the walk is announced once. The copy asks first.
  $all = $d; $base = Join-Path $env:TEMP "fm-uiacmp-$PID"; $d = "$base\vlevo"
  New-Item -ItemType Directory "$d\spolu", "$base\vpravo\spolu" | Out-Null
  try {
    $when = (Get-Date).AddDays(-5)
    foreach ($f in 'vlevo\spolu\x.txt', 'vpravo\spolu\x.txt', 'vlevo\spolu\navic.txt', 'vlevo\a.txt', 'vlevo\b.txt', 'vpravo\b.txt', 'vpravo\c.txt') {
      [IO.File]::WriteAllText("$base\$f", 'text'); [IO.File]::SetLastWriteTime("$base\$f", $when)
    }
    [IO.File]::SetLastWriteTime("$base\vpravo\b.txt", $when.AddHours(1))
    $env:FM_DEV_DIALOGS = '1'
    Other @('--dev-keys', "size:1200:700,wait:300,edit:ctrl+shift+d,wait:500,go:$base\vpravo,wait:6000,shift+f2,wait:60000") {
      param($r)
      [Ev]::Said.Clear()
      [System.Windows.Automation.Automation]::AddAutomationEventHandler([System.Windows.Automation.AutomationElement]::NotificationEvent, $r, [System.Windows.Automation.TreeScope]::Subtree, [Delegate]::CreateDelegate([System.Windows.Automation.AutomationEventHandler], [Ev].GetMethod('OnSaid')))
      function Until($f) { for ($i = 0; $i -lt 300; $i++) { $v = & $f; if ($v) { return $v }; Start-Sleep -Milliseconds 100 }; $null }
      $bars = { @(Kids $r | Where-Object { $_.Current.Name -like 'Porovnání: *' -and $_.Current.Name -notlike '*se…*' }) }
      $two = @(Until { $b = @(& $bars); if ($b.Count -eq 2) { $b } })
      "  comparison: " + (($two | ForEach-Object { "$($_.Current.ControlType.ProgrammaticName.Substring(12)) '$($_.Current.Name)' [$((Kids $_ | ForEach-Object { $_.Current.Name }) -join ', ')]" }) -join ' | ')
      Check 'both bars say what was found' ($two.Count -eq 2 -and $two[0].Current.Name -eq 'Porovnání: Jen tady 2' -and $two[1].Current.Name -eq 'Porovnání: Jen tady 1, novější 1')
      $copy = @(Kids $two[0])[0]; $more = @(Kids $two[0])[1]
      Check 'copy button' ($copy.Current.Name -eq 'Kopírovat doprava (2)' -and $copy.Current.IsEnabled -and $more.Current.Name -eq 'Další možnosti porovnání')
      $help = { param($side, $name) $l = Kids $r | Where-Object { $_.Current.Name -like "$side panel: *" } | Select-Object -First 1; (Kids $l | Where-Object { $_.Current.Name -eq $name }).Current.HelpText }
      "  rows: '$(& $help 'Levý' 'a.txt')', '$(& $help 'Levý' 'b.txt')', '$(& $help 'Pravý' 'b.txt')', '$(& $help 'Levý' 'spolu')'"
      Check 'rows say their marks' ((& $help 'Levý' 'a.txt') -like '*jen vlevo*' -and (& $help 'Levý' 'b.txt') -like '*starší než vpravo*' -and (& $help 'Pravý' 'b.txt') -like '*novější než vlevo*' -and (& $help 'Levý' 'spolu') -like '*uvnitř 1 rozdíl*')
      "  said: $([Ev]::Said -join ' | ')"
      Check 'the end is announced once' (@([Ev]::Said | Where-Object { $_ -like 'Jen tady*' }).Count -eq 1)
      $copy.GetCurrentPattern($Inv).Invoke()
      $ask = $A::FromHandle([Acc]::Window($r.Current.ProcessId, '#32770')); Start-Sleep -Milliseconds 500
      $all16 = @($ask.FindAll([System.Windows.Automation.TreeScope]::Descendants, [System.Windows.Automation.Condition]::TrueCondition))
      "  question: " + (($all16 | ForEach-Object { "'$($_.Current.Name)'" }) -join ', ')
      Check 'it asks first' ([bool]($all16 | Where-Object { $_.Current.Name -like 'Kopírovat doprava 2 chybějící položky (*' }) -and -not (Test-Path "$base\vpravo\a.txt"))
      [Acc]::Press(($all16 | Where-Object { $_.Current.Name -eq 'Kopírovat' } | Select-Object -First 1).Current.NativeWindowHandle)
      $null = Until { $b = @(& $bars); $b.Count -eq 2 -and @(Kids $b[0])[0].Current.Name -eq 'Kopírovat doprava' }
      $copy = @(Kids @(& $bars)[0])[0]
      "  after: $((& $bars | ForEach-Object { $_.Current.Name }) -join ' | '), '$($copy.Current.Name)' $($copy.Current.IsEnabled), row '$(& $help 'Levý' 'a.txt')', files $((Get-ChildItem -Recurse -Name "$base\vpravo") -join ', ')"
      Check 'copied, nothing more to copy' ((Test-Path "$base\vpravo\a.txt") -and (Test-Path "$base\vpravo\spolu\navic.txt") -and -not $copy.Current.IsEnabled -and (& $help 'Levý' 'a.txt') -like '*stejné*')
    }
  } finally { $env:FM_DEV_DIALOGS = $null; Remove-Item -Recurse -Force $base; $d = $all }
  # 19. The resize sheet over pictures of its own.
  Add-Type -AssemblyName System.Drawing
  $all = $d; $d = Join-Path $env:TEMP "fm-uia-pic-$PID"; New-Item -ItemType Directory $d | Out-Null
  try {
    foreach ($n in 'a.png', 'b.png') { $b = New-Object System.Drawing.Bitmap 400, 300; $b.Save("$d\$n"); $b.Dispose() }
    Other @('--dev-keys', 'selall,resize:,wait:800') {
      param($r)
      $sheet = Named $r $CT::Group 'Změnit velikost: 2 obrázky'; $c = @(Kids $sheet)
      "  resize: " + (($c | ForEach-Object { "$($_.Current.ControlType.ProgrammaticName.Substring(12)) '$($_.Current.Name)'" }) -join ', ')
      $on = { @(Kids $sheet | Where-Object { $_.Current.ControlType -eq $CT::RadioButton -and $_.GetCurrentPattern($Sel).Current.IsSelected } | ForEach-Object { $_.Current.Name }) -join ',' }
      Check 'resize sheet' ((& $on) -eq 'Střední 1920' -and $c.Count -eq 6 -and $sheet.Current.HelpText -match '^a\.png: 400\s×\s300, zůstane beze změny$')
      $edits = @(Kids $r | Where-Object { $_.Current.ClassName -eq 'Edit' } | ForEach-Object { [Acc]::Name($_.Current.NativeWindowHandle) })
      Check 'resize field' ($edits -contains 'Delší strana nejvýš v pixelech')
      $c[0].GetCurrentPattern($Sel).Select(); Start-Sleep -Milliseconds 400
      Check 'another size picked' ((& $on) -eq 'Malé 1280')
    }
    Other @('--dev-keys', 'selall,resize:200,wait:800') {
      param($r)
      $sheet = Named $r $CT::Group 'Změnit velikost*'
      "  resized: $($sheet.Current.HelpText)"
      Check 'what becomes of the picture' ($sheet.Current.HelpText -match '^a\.png: 400\s×\s300 → 200\s×\s150$')
      (Named $sheet $CT::Button 'Změnit velikost').GetCurrentPattern($Inv).Invoke()
      $made = { (Test-Path -LiteralPath "$d\a – 200 px.png") -and (Test-Path -LiteralPath "$d\b – 200 px.png") }
      for ($i = 0; $i -lt 300 -and -not (& $made); $i++) { Start-Sleep -Milliseconds 100 }
      Check 'smaller pictures made' (& $made)
    }
  } finally { Remove-Item -Recurse -Force $d; $d = $all }
  # 20. A picture of its own in Quick Look: turned in the file, cropped into a new one.
  $all = $d; $d = Join-Path $env:TEMP "fm-uia-crop-$PID"; New-Item -ItemType Directory $d | Out-Null
  try {
    $b = New-Object System.Drawing.Bitmap 400, 300; $b.Save("$d\a.png"); $b.Dispose(); $first = (Get-FileHash "$d\a.png").Hash
    Other @('--dev-keys', 'size:1100:700,sel:0,ql,wait:800') {
      param($r)
      $ql = $A::FromHandle([Acc]::Window($r.Current.ProcessId, 'FmQuickLook'))
      $right = Wait $ql 'Otočit doprava'; $c = @(Kids $ql)
      "  picture: " + (($c | ForEach-Object { "$($_.Current.ControlType.ProgrammaticName.Substring(12)) '$($_.Current.Name)' $($_.Current.AcceleratorKey)" }) -join ', ')
      Check 'buttons of a picture' ((($c | ForEach-Object { "$($_.Current.Name) $($_.Current.AcceleratorKey)" }) -join ',') -eq 'Otočit doleva Shift+R,Otočit doprava R,Oříznout C,Otevřít Enter')
      [Ev]::Said.Clear()
      [System.Windows.Automation.Automation]::AddAutomationEventHandler([System.Windows.Automation.AutomationElement]::NotificationEvent, $ql, [System.Windows.Automation.TreeScope]::Subtree, [Delegate]::CreateDelegate([System.Windows.Automation.AutomationEventHandler], [Ev].GetMethod('OnSaid')))
      $right.GetCurrentPattern($Inv).Invoke()
      for ($i = 0; $i -lt 300 -and (Get-FileHash "$d\a.png").Hash -eq $first; $i++) { Start-Sleep -Milliseconds 100 }
      Start-Sleep -Milliseconds 500; $script:turned = (Get-FileHash "$d\a.png").Hash
      Check 'turned in the file' ($turned -ne $first)
      "  said: $([Ev]::Said -join ' | ')"
      Check 'a turn is announced once' (@([Ev]::Said | Where-Object { $_ -like 'Otočeno*' }).Count -eq 1 -and [Ev]::Said -contains 'Otočeno doprava')
      (Wait $ql 'Oříznout').GetCurrentPattern($Inv).Invoke()
      $frame = Wait $ql 'Výřez'; $save = Wait $ql 'Uložit výřez'; $c = @(Kids $ql)
      "  crop: " + (($c | ForEach-Object { "$($_.Current.LocalizedControlType) '$($_.Current.Name)' $($_.Current.IsEnabled)" }) -join ', ')
      $size = { $frame.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern).Current.Value }
      Check 'frame of the crop' ((& $size) -match '^300 × 400 px, od 0, 0$' -and $frame.Current.HasKeyboardFocus -and -not $save.Current.IsEnabled)
      (Wait $ql 'Zrušit').GetCurrentPattern($Inv).Invoke(); $null = Wait $ql 'Oříznout'
      Check 'the crop is left alone' (@(Kids $ql | Where-Object { $_.Current.Name -eq 'Výřez' }).Count -eq 0)
    }
    # The mouse has no way through UI Automation: the frame is moved by the keys of the dev run.
    Other @('--dev-keys', 'size:1100:700,sel:0,ql,wait:1500,ql:c,ql:ctrl+shift+left,wait:60000') {
      param($r)
      $ql = $A::FromHandle([Acc]::Window($r.Current.ProcessId, 'FmQuickLook')); $save = Wait $ql 'Uložit výřez'
      for ($i = 0; $i -lt 300 -and -not $save.Current.IsEnabled; $i++) { Start-Sleep -Milliseconds 100 }
      $value = (Wait $ql 'Výřez').GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern).Current.Value
      $save.GetCurrentPattern($Inv).Invoke()
      for ($i = 0; $i -lt 300 -and $ql.Current.Name -notlike 'a – výřez.png, *'; $i++) { Start-Sleep -Milliseconds 100 }
      "  cropped: $value, '$($ql.Current.Name)'"
      Check 'cropped into a new file' ($value -eq '290 × 400 px, od 0, 0' -and (Test-Path -LiteralPath "$d\a – výřez.png") -and $ql.Current.Name -like 'a – výřez.png, *' -and (Get-FileHash "$d\a.png").Hash -eq $turned)
    }
  } finally { Remove-Item -Recurse -Force $d; $d = $all }
  # 21. The sheet that merges pictures and PDFs, over files of its own.
  $all = $d; $d = Join-Path $env:TEMP "fm-uia-pdf-$PID"; New-Item -ItemType Directory $d | Out-Null
  try {
    foreach ($n in 'a.png', 'b.png') { $b = New-Object System.Drawing.Bitmap 40, 30; $b.Save("$d\$n"); $b.Dispose() }
    Set-Content -Encoding ascii "$d\c.pdf" 'none'
    Other @('--dev-keys', 'selall,merge,wait:2500') {
      param($r)
      $sheet = Named $r $CT::Group 'Sloučit do PDF: 3 soubory'
      $say = { (Kids $sheet | Where-Object { $_.Current.ControlType -eq $CT::ListItem } | ForEach-Object { $_.Current.Name }) -join ' | ' }
      $on = { (Kids $sheet | Where-Object { $_.Current.ControlType -eq $CT::Button -and $_.Current.IsEnabled } | ForEach-Object { $_.Current.Name }) -join ',' }
      "  merge: $(& $say); $(& $on); $($sheet.Current.HelpText)"
      Check 'what stays out is counted' ($sheet.Current.HelpText -eq '1 soubor se nesloučí')
      Check 'merge sheet' ((& $say) -eq '1 z 3, a.png, obrázek | 2 z 3, b.png, obrázek | 3 z 3, c.pdf, nejde přečíst' -and (& $on) -eq 'Dolů,Zrušit,Sloučit')
      $row = @(Kids $sheet)[1]; $row.GetCurrentPattern($Sel).Select(); Start-Sleep -Milliseconds 400
      Check 'row picked' ((& $on) -eq 'Nahoru,Dolů,Zrušit,Sloučit' -and @(Kids $sheet)[1].GetCurrentPattern($Sel).Current.IsSelected)
      (Named $sheet $CT::Button 'Nahoru').GetCurrentPattern($Inv).Invoke(); Start-Sleep -Milliseconds 400
      "  moved: $(& $say)"
      Check 'row moved' ((& $say) -like '1 z 3, b.png, obrázek | 2 z 3, a.png*' -and @(Kids $sheet)[0].GetCurrentPattern($Sel).Current.IsSelected)
      [Ev]::Said.Clear()
      [System.Windows.Automation.Automation]::AddAutomationEventHandler([System.Windows.Automation.AutomationElement]::NotificationEvent, $r, [System.Windows.Automation.TreeScope]::Subtree, [Delegate]::CreateDelegate([System.Windows.Automation.AutomationEventHandler], [Ev].GetMethod('OnSaid')))
      (Named $sheet $CT::Button 'Sloučit').GetCurrentPattern($Inv).Invoke()
      $made = Join-Path $d "$(Split-Path $d -Leaf).pdf"
      for ($i = 0; $i -lt 300 -and -not (Test-Path $made); $i++) { Start-Sleep -Milliseconds 100 }
      Check 'merged PDF made' (Test-Path $made)
      for ($i = 0; $i -lt 300 -and -not ([Ev]::Said -like '*V PDF chyb*'); $i++) { Start-Sleep -Milliseconds 100 }
      "  said: $([Ev]::Said -join ' | ')"
      Check 'what is missing is announced' ([bool]([Ev]::Said -like '*V PDF chybí „c.pdf“ (nejde přečíst).'))
    }
  } finally { Remove-Item -Recurse -Force $d; $d = $all }
  # 22. The filter of a column with the keys: its header says that it is open (1) and closed (0), a value that it is ticked (1), and how many
  # files are left is announced.
  $all = $d; $d = Join-Path $env:TEMP "fm-uia-filter-$PID"; New-Item -ItemType Directory $d | Out-Null
  try {
    foreach ($n in 'a.txt', 'z.txt') { [IO.File]::WriteAllText("$d\$n", 'text') }
    Other @('--dev-view', 'list', '--dev-keys', 'size:1100:700,sel:0,wait:6000,shift+tab,wait:500,down,wait:800,space,wait:800,esc,wait:60000') {
      param($r)
      [Ev]::Said.Clear(); [Ev]::Prop.Clear()
      [System.Windows.Automation.Automation]::AddAutomationEventHandler([System.Windows.Automation.AutomationElement]::NotificationEvent, $r, [System.Windows.Automation.TreeScope]::Subtree, [Delegate]::CreateDelegate([System.Windows.Automation.AutomationEventHandler], [Ev].GetMethod('OnSaid')))
      [System.Windows.Automation.Automation]::AddAutomationPropertyChangedEventHandler($r, [System.Windows.Automation.TreeScope]::Subtree, [Delegate]::CreateDelegate([System.Windows.Automation.AutomationPropertyChangedEventHandler], [Ev].GetMethod('OnProp')), @([System.Windows.Automation.TogglePattern]::ToggleStateProperty, [System.Windows.Automation.ExpandCollapsePattern]::ExpandCollapseStateProperty))
      for ($i = 0; $i -lt 200 -and [Ev]::Prop.Count -lt 3; $i++) { Start-Sleep -Milliseconds 100 }
      Start-Sleep -Milliseconds 500
      "  filter: $([Ev]::Prop -join ' | '); said: $([Ev]::Said -join ' | ')"
      Check 'a filter says its states' ([Ev]::Prop.Count -eq 3 -and [Ev]::Prop[0] -like 'Název*: 1' -and [Ev]::Prop[1] -eq 'A–H, 1: 1' -and [Ev]::Prop[2] -like 'Název, filtrováno*: 0')
      Check 'what is left is announced once' (@([Ev]::Said | Where-Object { $_ -eq '1 z 2 položek' }).Count -eq 1)
    }
  } finally { Remove-Item -Recurse -Force $d; $d = $all }
  "RESULT ok=$ok bad=[$($bad -join ', ')]"
} finally {
  if (-not $p.HasExited) { Stop-Process -Id $p.Id -Force }
}
