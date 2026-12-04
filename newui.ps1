# ---------- window ----------
# The .cmd starts PowerShell hidden, so any startup error is shown in a message box.
try {
$hw = Get-Hardware
$s = Load-Settings
if ($NoGui) { Start-Game $s $hw; exit }
if ($Warm) {
    if (-not (Test-Ready $s)) { exit 1 }
    Set-GameEnv $s (Get-Tier $hw $s); $p = Start-Process -FilePath (New-PrepCmd $hw $false) -WorkingDirectory $Root -NoNewWindow -Wait -PassThru; exit $p.ExitCode
}

# ---------- palette ----------
$Accent = [Drawing.Color]::FromArgb(255, 59, 48)
$AccentDim = [Drawing.Color]::FromArgb(120, 30, 26)
$Bg = [Drawing.Color]::FromArgb(13, 14, 17)
$Card = [Drawing.Color]::FromArgb(23, 26, 32)
$CardHi = [Drawing.Color]::FromArgb(31, 35, 43)
$Edge = [Drawing.Color]::FromArgb(40, 44, 53)
$Text = [Drawing.Color]::FromArgb(234, 236, 242)
$Muted = [Drawing.Color]::FromArgb(138, 145, 158)
$Good = [Drawing.Color]::FromArgb(80, 200, 140)
$Ui = New-Object Drawing.Font('Segoe UI', 9.5)
$UiBold = New-Object Drawing.Font('Segoe UI Semibold', 9.5)
$Small = New-Object Drawing.Font('Segoe UI', 8.5)

function New-RoundedRegion($w, $h, $r) {
    $gp = New-Object Drawing.Drawing2D.GraphicsPath
    $gp.AddArc(0, 0, $r * 2, $r * 2, 180, 90)
    $gp.AddArc($w - $r * 2, 0, $r * 2, $r * 2, 270, 90)
    $gp.AddArc($w - $r * 2, $h - $r * 2, $r * 2, $r * 2, 0, 90)
    $gp.AddArc(0, $h - $r * 2, $r * 2, $r * 2, 90, 90)
    $gp.CloseFigure()
    New-Object Drawing.Region($gp)
}

$f = New-Object Windows.Forms.Form -Property @{
    Text = "jaxe++ $Version".Trim(); Size = '580,1140'; StartPosition = 'CenterScreen'
    FormBorderStyle = 'FixedSingle'; MaximizeBox = $false; BackColor = $Bg; ForeColor = $Text
    Font = $Ui
}

# header
$head = New-Object Windows.Forms.Panel -Property @{ Location = '0,0'; Size = '580,112'; BackColor = $Bg }
$head.Add_Paint({
    param($o, $e)
    $g = $e.Graphics
    $g.SmoothingMode = 'AntiAlias'
    $rect = New-Object Drawing.Rectangle 0, 0, $o.Width, $o.Height
    $brush = New-Object Drawing.Drawing2D.LinearGradientBrush $rect, ([Drawing.Color]::FromArgb(46, 16, 18)), $Bg, 0
    $g.FillRectangle($brush, $rect)
    $brush.Dispose()
    $pen = New-Object Drawing.Pen ([Drawing.Color]::FromArgb(60, $Accent)), 2
    $g.DrawLine($pen, 20, 82, 200, 82); $pen.Dispose()
})
$logo = New-Object Windows.Forms.Label -Property @{ Text = 'jaxe++'; Font = New-Object Drawing.Font('Segoe UI Black', 24); ForeColor = $Accent; Location = '20,4'; AutoSize = $true; BackColor = [Drawing.Color]::Transparent }
$tag = New-Object Windows.Forms.Label -Property @{ Text = 'performance launcher'; Font = $Small; ForeColor = $Muted; Location = '24,52'; AutoSize = $true; BackColor = [Drawing.Color]::Transparent }
$hwText = "$($hw.Gpu)  ·  $($hw.Gen), $($hw.VramGB) GB  ·  $($hw.Cpu)  ·  $($hw.RamGB) GB RAM"
if ($hw.Warning) { $hwText += "  ·  $($hw.Warning)" }
$hwl = New-Object Windows.Forms.Label -Property @{ Text = $hwText; Font = $Small; ForeColor = $Muted; Location = '20,80'; Size = '540,18'; AutoEllipsis = $true; BackColor = [Drawing.Color]::Transparent }
$head.Controls.AddRange(@($logo, $tag, $hwl))

# tab strip (owner drawn buttons)
$tabPlay = New-Object Windows.Forms.Button -Property @{ Text = 'PLAY SETTINGS'; Location = '20,122'; Size = '150,32'; FlatStyle = 'Flat'; BackColor = $AccentDim; ForeColor = $Text; Font = $UiBold }
$tabAll = New-Object Windows.Forms.Button -Property @{ Text = 'ALL SWITCHES'; Location = '176,122'; Size = '150,32'; FlatStyle = 'Flat'; BackColor = $Card; ForeColor = $Muted; Font = $UiBold }
foreach ($b in @($tabPlay, $tabAll)) { $b.FlatAppearance.BorderSize = 0 }

$pagePlay = New-Object Windows.Forms.Panel -Property @{ Location = '0,164'; Size = '578,800'; BackColor = $Bg; AutoScroll = $true }
$pageAll = New-Object Windows.Forms.Panel -Property @{ Location = '0,164'; Size = '578,800'; BackColor = $Bg; Visible = $false }

# ---------- settings rows, in cards ----------
$boxes = @{}
$tips = New-Object Windows.Forms.ToolTip -Property @{ AutoPopDelay = 30000; InitialDelay = 250; ReshowDelay = 100 }
$help = @{
    Console     = "Series S (Auto picks it): recommended. Steadier fps, less memory, vehicle damage and physics look right.`nSeries X: fuller detail, but heavier, more video memory, and damaged cars can show stretched panels."
    Resolution  = "720p and 540p are the render size, not the size on screen: the PC upscaler still presents Series S's 1080p. Series S: 720p renders 1280x720, 540p renders 960x540.`nAuto: the profile's own size: Series S 1080p (PC FSR from 720p), Series X 4K.`n1440p / 4K: the game renders and lays out its HUD for that size (a free community mod, downloaded once)."
    Upscaler    = "FSR 4 / FSR 3: the PC upscaler (sharper, needed for frame generation).`nOff: the game's own upscaler runs instead (can ghost on moving things)."
    UpscaleQuality = "How much the PC FSR renders before upscaling.`nSeries S (1080p): Quality = 720p, Balanced ~635p, Performance 540p.`nSeries X (4K): Quality 1440p, Balanced ~1270p, Performance 1080p."
    WorldDetail = "How far away buildings, trees and ground keep their full detail.`nPerformance: detail drops sooner, about 10 % more fps.`nBalanced: in between. High: full detail everywhere, slowest."
    FrameGen    = "Doubles the frames you see, not the game speed. Needs the Upscaler on. Below about 25 real fps it smears moving objects."
    Performance = "For PCs with 8 GB of video memory and 16 GB of RAM (goal: a steady 30 fps): Series S at 1080p, PC FSR from 540p, Low quality memory, world detail Performance, textures at most 512 px.`n720p survives it; everything else above is overwritten."
    Ultrawide   = "On: on a monitor wider than 16:9 the game runs at the monitor's size with the right FOV and HUD (a free community mod, downloaded once)."
    AntiLag     = "AMD Radeon Anti-Lag 2: less delay between your input and the picture. Off while frame generation is on."
    Precompile  = "Compiles the shaders earlier sessions met before the game starts, so play does not stutter. A second when nothing changed."
    RenderScale = "The resolution the game actually renders before upscaling. 75 % of 1080p is 810p, 50 % is 540p, 10 % is 108p.`nSeries X: the title's own upscaler (its largest render size stays at 2/3 for anything below).`nSeries S: the game's own upscaler, or the PC FSR's nearest step when FSR runs.`nBelow 67 % the game's own upscaler is clamped up to 67 % (0.5 crashed it in testing)."
    Memory      = "Memory only: nothing about the picture changes.`n32 GB RAM + 12 GB VRAM: bigger texture cache and card windows, larger upload and scratch spares, more lists and snapshots kept, the game's memory stays in RAM instead of being backed by a file on the SSD, and things idle longer before being thrown away. That is what removes the spikes when the world streams in.`nAuto: the profile your quality/console rows give."
    TextureMax  = "The largest texture the emulator will upload, in pixels. Higher = sharper distant textures and fewer re-uploads; it costs video memory."
    TextureRoom = "How much of the video memory budget textures may fill before old ones are dropped."
    CardBuffers = "Room for the game's buffers in the card's memory instead of system RAM over PCIe."
    UploadSpare = "Upload memory kept ready between frames. Larger = fewer stalls when new geometry arrives."
    PipelineWorkers = "Threads that build pipelines. More is faster on 12+ threads, fewer leaves the game more CPU."
    Logging     = "Normal writes a detailed log per run (useful when something goes wrong, it costs a little I/O).`nQuiet logs only warnings and errors: slightly less work per frame, no debugging detail."
    Efficiency  = "Windows' power saving (background throttling).`nFull speed stops Windows slowing the game down as a background program: full clocks and fast cores."
    Preset      = "One click sets every row.`nRX 7700 XT 12 GB (max fps): made for a Radeon RX 7700 XT (12 GB) with 32 GB of RAM. Series S at a 540p render, PC FSR 4 to 1080p, Low quality memory, the 32 GB / 12 GB memory and streaming profile, world detail Performance, Anti-Lag 2, full speed, logging left detailed so a later run's log still names what it does.`nMax fps: 720p at 67 % 3D, Performance mode, Anti-Lag, full speed.`nBalanced: 1080p at 75 % 3D, Balanced detail.`nPretty: 1080p at 100 % 3D, High quality, High detail."
}
$script:cy = 0
function New-Card($title, $height) {
    $p = New-Object Windows.Forms.Panel -Property @{ Location = "12,$script:cy"; Size = "532,$height"; BackColor = $Card }
    $p.Region = New-RoundedRegion 532 $height 12
    $p.Add_Paint({
        param($o, $e)
        $g = $e.Graphics
        $g.SmoothingMode = 'AntiAlias'
        $pen = New-Object Drawing.Pen $Edge, 1
        $path = New-Object Drawing.Drawing2D.GraphicsPath
        $path.AddArc(0, 0, 24, 24, 180, 90); $path.AddArc($o.Width - 25, 0, 24, 24, 270, 90)
        $path.AddArc($o.Width - 25, $o.Height - 25, 24, 24, 0, 90); $path.AddArc(0, $o.Height - 25, 24, 24, 90, 90)
        $path.CloseFigure(); $g.DrawPath($pen, $path); $pen.Dispose(); $path.Dispose()
    })
    $l = New-Object Windows.Forms.Label -Property @{ Text = $title.ToUpper(); Font = $Small; ForeColor = $Muted; Location = '14,8'; AutoSize = $true; BackColor = [Drawing.Color]::Transparent }
    $p.Controls.Add($l)
    $pagePlay.Controls.Add($p)
    $script:cy += $height + 8
    $script:cardRow = 32
    $p
}
function Add-Row($card, $label, $key, $items) {
    $l = New-Object Windows.Forms.Label -Property @{ Text = $label; Font = $Ui; ForeColor = $Text; Location = '14,' + ($script:cardRow + 5); Size = '188,20'; BackColor = [Drawing.Color]::Transparent }
    $c = New-Object Windows.Forms.ComboBox -Property @{ DropDownStyle = 'DropDownList'; Location = '206,' + $script:cardRow; Size = '304,26'; BackColor = $CardHi; ForeColor = $Text; FlatStyle = 'Flat'; Font = $Ui }
    $c.Items.AddRange($items); $c.SelectedItem = $s[$key]
    if ($c.SelectedIndex -lt 0) {
        $base = "$($s[$key])" -replace ' \(.*$', ''
        $same = @($items | Where-Object { ($_ -replace ' \(.*$', '') -eq $base })
        if ($same) { $c.SelectedItem = $same[0] } else { $c.SelectedIndex = 0 }
    }
    if ($help[$key]) { $tips.SetToolTip($l, $help[$key]); $tips.SetToolTip($c, $help[$key]); $l.ForeColor = $Text }
    $card.Controls.AddRange(@($l, $c)); $boxes[$key] = $c; $script:cardRow += 32
}

$cardPreset = New-Card 'Preset' 74
Add-Row $cardPreset 'One click' 'Preset' @('Custom', 'RX 7700 XT 12 GB (max fps)', 'Max fps (720p, 67% 3D)', 'Balanced (1080p, 75% 3D)', 'Pretty (1080p, 100% 3D)')

$cardPic = New-Card 'Picture' 246
Add-Row $cardPic 'Resolution' 'Resolution' @('Auto', '540p', '720p', '1080p', '1440p', '4K')
Add-Row $cardPic '3D render scale' 'RenderScale' @('Auto', '100%', '90%', '85%', '80%', '75%', '67%', '60%', '50%', '40%', '33%', '25%', '20%', '15%', '10%')
Add-Row $cardPic 'Upscaler' 'Upscaler' @('Auto', 'FSR 4', 'FSR 3', 'Off')
Add-Row $cardPic 'Upscale quality' 'UpscaleQuality' @('Performance', 'Balanced', 'Quality')
Add-Row $cardPic 'Frame generation' 'FrameGen' @('Off', 'Auto (newest for this card)', 'FSR 3 FG', 'FSR 4 FG')
Add-Row $cardPic 'World detail' 'WorldDetail' @('Performance', 'Balanced', 'High')

$cardPerf = New-Card 'Performance' 246
Add-Row $cardPerf 'Quality' 'Quality' @('Auto', 'High', 'Medium', 'Low')
Add-Row $cardPerf 'Console profile' 'Console' @('Auto', 'Series S', 'Series X (heavier)')
Add-Row $cardPerf 'Frame rate' 'FrameRate' @('Locked 30', 'Locked 45', 'Locked 60', 'Uncapped (unstable)')
Add-Row $cardPerf 'Performance mode' 'Performance' @('Off', 'On')
Add-Row $cardPerf 'Power throttling' 'Efficiency' @('Auto', 'Full speed')
Add-Row $cardPerf 'Anti-Lag 2' 'AntiLag' @('Off', 'On')

$cardMem = New-Card 'Memory and streaming' 274
Add-Row $cardMem 'Memory profile' 'Memory' @('Auto', '32 GB RAM + 12 GB VRAM')
Add-Row $cardMem 'Texture cache' 'TextureMax' @('Auto', '512', '1024', '2048', '3072')
Add-Row $cardMem 'Texture room' 'TextureRoom' @('Auto', '65%', '75%', '85%')
Add-Row $cardMem 'Card buffers' 'CardBuffers' @('Auto', '512', '1024', '2048')
Add-Row $cardMem 'Upload spares' 'UploadSpare' @('Auto', '256', '512', '1024')
Add-Row $cardMem 'Pipeline workers' 'PipelineWorkers' @('Auto', '2', '4', '6')
Add-Row $cardMem 'Logging' 'Logging' @('Normal', 'Quiet')

$cardDisp = New-Card 'Display and startup' 232
Add-Row $cardDisp 'Window' 'Window' @('Borderless', 'Windowed')
Add-Row $cardDisp 'Ultrawide' 'Ultrawide' @('Off', 'On')
Add-Row $cardDisp 'Ray tracing' 'RayTracing' @('Off', 'Software')
Add-Row $cardDisp 'F3 overlay at start' 'Overlay' @('Off', 'On')
Add-Row $cardDisp 'Mouse and keyboard' 'Mouse' @('On', 'Off')
$skipIntro = New-Object Windows.Forms.CheckBox -Property @{ Text = 'Skip intro movie'; Location = '14,' + ($script:cardRow + 6); Size = '300,24'; ForeColor = $Text; BackColor = [Drawing.Color]::Transparent; Font = $Ui; Checked = ($s.SkipIntro -eq 'On') }
$tips.SetToolTip($skipIntro, 'Fast-forwards startup videos before gameplay. In-game cutscenes are unaffected.')
$cardDisp.Controls.Add($skipIntro)
$cardDisp.Height = $script:cardRow + 40
$cardDisp.Region = New-RoundedRegion 532 $cardDisp.Height 12

$cardGame = New-Card 'Game folder' 72
$gt = New-Object Windows.Forms.TextBox -Property @{ Text = $s.GameDir; Location = '14,30'; Size = '382,26'; BackColor = $CardHi; ForeColor = $Text; BorderStyle = 'FixedSingle'; Font = $Ui }
$gb = New-Object Windows.Forms.Button -Property @{ Text = 'Browse'; Location = '404,29'; Size = '114,28'; FlatStyle = 'Flat'; BackColor = $CardHi; ForeColor = $Text; Font = $Small }
$gb.FlatAppearance.BorderColor = $Edge
$gb.Add_Click({ $d = New-Object Windows.Forms.FolderBrowserDialog; if ($d.ShowDialog() -eq 'OK') { $gt.Text = $d.SelectedPath } })
$cardGame.Controls.AddRange(@($gt, $gb))

# summary + play
# footer: always on screen, the cards above it scroll
$footer = New-Object Windows.Forms.Panel -Property @{ Dock = 'Bottom'; Height = 132; BackColor = $Bg }
$tierl = New-Object Windows.Forms.Label -Property @{ Location = '14,4'; Size = '540,30'; ForeColor = $Muted; Font = $Small; BackColor = [Drawing.Color]::Transparent }
$play = New-Object Windows.Forms.Button -Property @{ Text = 'PLAY'; Location = '14,34'; Size = '540,48'; FlatStyle = 'Flat'; BackColor = $Accent; ForeColor = 'White'; Font = New-Object Drawing.Font('Segoe UI Semibold', 15) }
$play.FlatAppearance.BorderSize = 0
$play.Add_Click({ Read-Form; Save-Settings $s; Start-Game $s $hw })
$footer.Controls.AddRange(@($tierl, $play))
$mini = @(
    @('Warm Shaders', { Read-Form; Save-Settings $s; Start-Warm $s $hw }), @('Fix Shaders', { Reset-Shaders }), @('Import Save', { Import-Save }),
    @('Logs', { New-Item -ItemType Directory -Force "$Root\logs" | Out-Null; Start-Process "$Root\logs" }), @('Updates', { Check-Update })
)
$x = 14
foreach ($b in $mini) {
    $bt = New-Object Windows.Forms.Button -Property @{ Text = $b[0]; Location = "$x,88"; Size = '100,30'; FlatStyle = 'Flat'; BackColor = $Card; ForeColor = $Text; Font = $Small }
    $bt.FlatAppearance.BorderColor = $Edge; $bt.FlatAppearance.BorderSize = 1
    $bt.Add_Click($b[1]); $footer.Controls.Add($bt); $x += 102
}

# ---------- all switches ----------
$swHead = New-Object Windows.Forms.Label -Property @{ Text = 'EVERY SWITCH'; Font = $Small; ForeColor = $Muted; Location = '20,8'; AutoSize = $true }
$search = New-Object Windows.Forms.TextBox -Property @{ Location = '20,28'; Size = '400,26'; BackColor = $CardHi; ForeColor = $Text; BorderStyle = 'FixedSingle'; Font = $Ui }
$searchTxt = New-Object Windows.Forms.Label -Property @{ Text = 'filter by name or value'; Font = $Small; ForeColor = $Muted; Location = '24,32'; Size = '300,18'; BackColor = [Drawing.Color]::Transparent }
$search.Add_GotFocus({ $searchTxt.Visible = $false })
$search.Add_LostFocus({ if (-not $search.Text) { $searchTxt.Visible = $true } })
$searchTxt.Add_Click({ $search.Focus() })
$clearSw = New-Object Windows.Forms.Button -Property @{ Text = 'Clear all'; Location = '432,27'; Size = '116,28'; FlatStyle = 'Flat'; BackColor = $Card; ForeColor = $Text; Font = $Small }
$clearSw.FlatAppearance.BorderColor = $Edge

$grid = New-Object Windows.Forms.DataGridView -Property @{
    Location = '20,64'; Size = '528,600'; BackgroundColor = $Card; GridColor = $Edge
    BorderStyle = 'None'; RowHeadersVisible = $false; AllowUserToAddRows = $false; AllowUserToDeleteRows = $false
    AutoSizeColumnsMode = 'Fill'; ColumnHeadersHeight = 30; RowTemplate = (New-Object Windows.Forms.DataGridViewRow -Property @{ Height = 24 })
    EnableHeadersVisualStyles = $false; Font = $Small; ForeColor = $Text; SelectionMode = 'FullRowSelect'
}
$grid.ColumnHeadersDefaultCellStyle.BackColor = $CardHi
$grid.ColumnHeadersDefaultCellStyle.ForeColor = $Muted
$grid.ColumnHeadersDefaultCellStyle.Font = $UiBold
$grid.DefaultCellStyle.BackColor = $Card
$grid.DefaultCellStyle.ForeColor = $Text
$grid.DefaultCellStyle.SelectionBackColor = [Drawing.Color]::FromArgb(52, 30, 32)
$grid.DefaultCellStyle.SelectionForeColor = $Text
$grid.Columns.Add('Switch', 'Switch') | Out-Null
$grid.Columns.Add('Value', 'Value') | Out-Null
$grid.Columns[0].ReadOnly = $true
$grid.Columns[0].FillWeight = 62

# Every JAXE_* switch this build knows: the list is switches.txt beside the launcher, read from the source.
$known = @()
$swFile = Join-Path $Root 'switches.txt'
if (Test-Path -LiteralPath $swFile) { $known = @(Get-Content -LiteralPath $swFile | Where-Object { $_ -match '^JAXE_[A-Z0-9_]{2,}$' }) }
$set = @{}
foreach ($kv in ($s.Extra -split ';')) { if ($kv.Trim() -match '^((?:JAXE|MIMALLOC)_\w+)=(.*)$') { $set[$Matches[1]] = $Matches[2].Trim() } }
foreach ($n in $known) { $v = if ($set.ContainsKey($n)) { $set[$n] } else { '' }; [void]$grid.Rows.Add($n, $v) }

$search.Add_TextChanged({
    $q = $search.Text.Trim().ToLower()
    foreach ($r in $grid.Rows) { $r.Visible = (-not $q) -or $r.Cells[0].Value.ToString().ToLower().Contains($q) -or $r.Cells[1].Value.ToString().ToLower().Contains($q) }
})
$clearSw.Add_Click({ foreach ($r in $grid.Rows) { $r.Cells[1].Value = '' } })
$pageAll.Controls.AddRange(@($swHead, $search, $searchTxt, $clearSw, $grid))

# ---------- state ----------
function Read-Form {
    foreach ($k in $boxes.Keys) { $s[$k] = [string]$boxes[$k].SelectedItem }
    $s.SkipIntro = if ($skipIntro.Checked) { 'On' } else { 'Off' }
    $s.GameDir = $gt.Text.Trim()
    $pairs = @()
    foreach ($r in $grid.Rows) {
        $v = "$($r.Cells[1].Value)".Trim()
        if ($v) { $pairs += "$($r.Cells[0].Value)=$v" }
    }
    $s.Extra = ($pairs -join ';')
}
function Show-Tier {
    Read-Form
    $t = Get-Tier $hw $s
    $tierl.Text = 'This PC: ' + $t.Summary
    $boxes.UpscaleQuality.Enabled = ($t.Console -eq 'series-x')
}
foreach ($c in $boxes.Values) { $c.Add_SelectedIndexChanged({ Show-Tier }) }
$script:applyingPreset = $false
$boxes.Preset.Add_SelectedIndexChanged({
    $script:applyingPreset = $true
    switch ([string]$boxes.Preset.SelectedItem) {
        'RX 7700 XT 12 GB (max fps)' {
            # The whole point is the render size, so the FSR step comes from the 540p row, never from
            # a 3D scale on top of it; memory and streaming come from the 32 GB / 12 GB profile.
            $boxes.Quality.SelectedItem = 'Low'; $boxes.Resolution.SelectedItem = '540p'; $boxes.Console.SelectedItem = 'Series S'
            $boxes.FrameRate.SelectedItem = 'Locked 60'; $boxes.Upscaler.SelectedItem = 'FSR 4'; $boxes.UpscaleQuality.SelectedItem = 'Performance'
            $boxes.FrameGen.SelectedItem = 'Off'; $boxes.WorldDetail.SelectedItem = 'Performance'; $boxes.RenderScale.SelectedItem = 'Auto'
            $boxes.Performance.SelectedItem = 'Off'; $boxes.AntiLag.SelectedItem = 'On'; $boxes.Efficiency.SelectedItem = 'Full speed'
            $boxes.Memory.SelectedItem = '32 GB RAM + 12 GB VRAM'
            $boxes.TextureMax.SelectedItem = '2048'; $boxes.TextureRoom.SelectedItem = '85%'
            $boxes.CardBuffers.SelectedItem = '2048'; $boxes.UploadSpare.SelectedItem = '1024'
            $boxes.PipelineWorkers.SelectedItem = 'Auto'; $boxes.Logging.SelectedItem = 'Normal'
        }
        'Max fps (720p, 67% 3D)' {
            $boxes.Quality.SelectedItem = 'Low'; $boxes.Resolution.SelectedItem = '720p'; $boxes.Console.SelectedItem = 'Series S'
            $boxes.FrameRate.SelectedItem = 'Locked 30'; $boxes.Upscaler.SelectedItem = 'FSR 4'; $boxes.UpscaleQuality.SelectedItem = 'Performance'
            $boxes.WorldDetail.SelectedItem = 'Performance'; $boxes.RenderScale.SelectedItem = '67%'; $boxes.Performance.SelectedItem = 'On'
            $boxes.AntiLag.SelectedItem = 'On'; $boxes.Efficiency.SelectedItem = 'Full speed'; $boxes.FrameGen.SelectedItem = 'Off'
        }
        'Balanced (1080p, 75% 3D)' {
            $boxes.Quality.SelectedItem = 'Medium'; $boxes.Resolution.SelectedItem = '1080p'; $boxes.Console.SelectedItem = 'Series S'
            $boxes.FrameRate.SelectedItem = 'Locked 30'; $boxes.Upscaler.SelectedItem = 'FSR 4'; $boxes.UpscaleQuality.SelectedItem = 'Balanced'
            $boxes.WorldDetail.SelectedItem = 'Balanced'; $boxes.RenderScale.SelectedItem = '75%'; $boxes.Performance.SelectedItem = 'Off'
            $boxes.AntiLag.SelectedItem = 'On'; $boxes.Efficiency.SelectedItem = 'Full speed'; $boxes.FrameGen.SelectedItem = 'Off'
        }
        'Pretty (1080p, 100% 3D)' {
            $boxes.Quality.SelectedItem = 'High'; $boxes.Resolution.SelectedItem = '1080p'; $boxes.Console.SelectedItem = 'Series S'
            $boxes.FrameRate.SelectedItem = 'Locked 30'; $boxes.Upscaler.SelectedItem = 'FSR 4'; $boxes.UpscaleQuality.SelectedItem = 'Quality'
            $boxes.WorldDetail.SelectedItem = 'High'; $boxes.RenderScale.SelectedItem = 'Auto'; $boxes.Performance.SelectedItem = 'Off'
            $boxes.AntiLag.SelectedItem = 'On'; $boxes.Efficiency.SelectedItem = 'Full speed'; $boxes.FrameGen.SelectedItem = 'Off'
        }
    }
    $script:applyingPreset = $false
    Show-Tier
})
foreach ($k in @('Quality', 'Resolution', 'Console', 'FrameRate', 'Upscaler', 'UpscaleQuality', 'WorldDetail', 'RenderScale', 'Performance', 'AntiLag', 'Efficiency', 'FrameGen', 'Memory', 'TextureMax', 'TextureRoom', 'CardBuffers', 'UploadSpare', 'PipelineWorkers', 'Logging')) {
    # A row the preset itself set must not turn the preset back into 'Custom'.
    $boxes[$k].Add_SelectedIndexChanged({ if (-not $script:applyingPreset -and $boxes.Preset.SelectedItem -ne 'Custom') { $boxes.Preset.SelectedItem = 'Custom' } })
}

function Show-Tab($which) {
    $pagePlay.Visible = ($which -eq 'play'); $pageAll.Visible = ($which -eq 'all')
    $tabPlay.BackColor = if ($which -eq 'play') { $AccentDim } else { $Card }
    $tabPlay.ForeColor = if ($which -eq 'play') { $Text } else { $Muted }
    $tabAll.BackColor = if ($which -eq 'all') { $AccentDim } else { $Card }
    $tabAll.ForeColor = if ($which -eq 'all') { $Text } else { $Muted }
}
$tabPlay.Add_Click({ Show-Tab 'play' })
$tabAll.Add_Click({ Show-Tab 'all' })

$f.Controls.AddRange(@($head, $tabPlay, $tabAll, $pagePlay, $pageAll, $footer))
$f.Add_FormClosing({ try { Read-Form; Save-Settings $s } catch { } })
Show-Tier
$f.StartPosition = 'Manual'
$work = [Windows.Forms.Screen]::PrimaryScreen.WorkingArea
if ($f.Height -gt $work.Height) { $f.Height = $work.Height }
$f.Location = New-Object Drawing.Point(($work.X + [math]::Max(0, ($work.Width - $f.Width) / 2)), ($work.Y + [math]::Max(0, ($work.Height - $f.Height) / 2)))
[void]$f.ShowDialog()
[Environment]::Exit(0)
} catch {
    [void][Windows.Forms.MessageBox]::Show("The launcher hit an error:`n`n$($_.Exception.Message)`n`n$($_.InvocationInfo.PositionMessage)", 'jaxe++', 'OK', 'Error')
    [Environment]::Exit(1)
}
