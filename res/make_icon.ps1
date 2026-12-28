# Generates res/app.ico  -  run once; the .ico is checked in.
Add-Type -AssemblyName System.Drawing

function New-Glyph([int]$S) {
    $bmp = New-Object System.Drawing.Bitmap($S, $S, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g   = [System.Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode     = 'AntiAlias'
    $g.InterpolationMode = 'HighQualityBicubic'
    $g.Clear([System.Drawing.Color]::Transparent)

    # rounded body
    $pad = [Math]::Max(0.0, $S * 0.02)
    $r   = [double]($S * 0.235)
    $x0 = $pad; $y0 = $pad; $x1 = $S - $pad; $y1 = $S - $pad
    $path = New-Object System.Drawing.Drawing2D.GraphicsPath
    $d = $r * 2
    $path.AddArc($x0, $y0, $d, $d, 180, 90)
    $path.AddArc($x1 - $d, $y0, $d, $d, 270, 90)
    $path.AddArc($x1 - $d, $y1 - $d, $d, $d, 0, 90)
    $path.AddArc($x0, $y1 - $d, $d, $d, 90, 90)
    $path.CloseFigure()

    $c1 = [System.Drawing.Color]::FromArgb(255, 44, 47, 54)
    $c2 = [System.Drawing.Color]::FromArgb(255, 20, 21, 25)
    $br = New-Object System.Drawing.Drawing2D.LinearGradientBrush(
            (New-Object System.Drawing.PointF(0, 0)),
            (New-Object System.Drawing.PointF(0, [float]$S)), $c1, $c2)
    $g.FillPath($br, $path)

    # hairline highlight on the top edge
    if ($S -ge 32) {
        $pen = New-Object System.Drawing.Pen(
            [System.Drawing.Color]::FromArgb(46, 255, 255, 255), [float]([Math]::Max(1.0, $S * 0.012)))
        $g.DrawPath($pen, $path); $pen.Dispose()
    }

    # crop brackets
    $t   = [Math]::Max(1.0, $S * 0.072)          # stroke
    $m   = $S * 0.235                            # margin from edge
    $len = $S * 0.150                            # arm length
    $pen = New-Object System.Drawing.Pen([System.Drawing.Color]::White, [float]$t)
    $pen.StartCap = 'Round'; $pen.EndCap = 'Round'; $pen.LineJoin = 'Round'
    $lo = $m; $hi = $S - $m
    foreach ($c in @(@($lo,$lo,1,1), @($hi,$lo,-1,1), @($lo,$hi,1,-1), @($hi,$hi,-1,-1))) {
        $cx = $c[0]; $cy = $c[1]; $sx = $c[2]; $sy = $c[3]
        $pts = @(
            (New-Object System.Drawing.PointF([float]($cx),           [float]($cy + $sy*$len))),
            (New-Object System.Drawing.PointF([float]($cx),           [float]($cy))),
            (New-Object System.Drawing.PointF([float]($cx + $sx*$len),[float]($cy)))
        )
        $g.DrawLines($pen, $pts)
    }

    # accent dot
    $ds = $S * 0.160
    $ab = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(255, 76, 141, 255))
    $g.FillEllipse($ab, [float](($S - $ds)/2), [float](($S - $ds)/2), [float]$ds, [float]$ds)

    $ab.Dispose(); $pen.Dispose(); $br.Dispose(); $path.Dispose(); $g.Dispose()
    return $bmp
}

# ---- pack into .ico -------------------------------------------------
# Large frames are PNG, without the chunks that only describe it.  The small
# ones are plain pixels:  for a PNG in the tray, Windows would load its image
# codecs into Argus.
$sizes   = @(16, 20, 24, 32, 40, 48, 64, 256)
$entries = @()
foreach ($s in $sizes) {
    $bmp = New-Glyph $s
    if ($s -le 32) {
        $mask = [int][Math]::Floor(($s + 31) / 32) * 4 * $s
        $data = New-Object System.IO.MemoryStream
        $bw   = New-Object System.IO.BinaryWriter($data)
        $bw.Write([uint32]40); $bw.Write([int32]$s); $bw.Write([int32]($s * 2))
        $bw.Write([uint16]1);  $bw.Write([uint16]32)
        $bw.Write((New-Object byte[] 24))
        for ($y = $s - 1; $y -ge 0; $y--) {              # bottom-up
            for ($x = 0; $x -lt $s; $x++) { $bw.Write([int32]$bmp.GetPixel($x, $y).ToArgb()) }
        }
        $bw.Write((New-Object byte[] $mask))
        $bw.Flush(); $bmp.Dispose()
        $entries += ,@($s, $data.ToArray())
        continue
    }
    $ms = New-Object System.IO.MemoryStream
    $bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
    $png = $ms.ToArray(); $ms.Dispose(); $bmp.Dispose()

    $data = New-Object System.IO.MemoryStream
    $data.Write($png, 0, 8)
    for ($at = 8; $at -lt $png.Length; $at += $length) {
        $length = 12 + (([int]$png[$at + 2] -shl 8) -bor $png[$at + 3])
        $name = [System.Text.Encoding]::ASCII.GetString($png, $at + 4, 4)
        if ($name -in 'IHDR', 'IDAT', 'IEND') { $data.Write($png, $at, $length) }
    }
    $entries += ,@($s, $data.ToArray())
}

$out = New-Object System.IO.MemoryStream
$w   = New-Object System.IO.BinaryWriter($out)
$w.Write([uint16]0); $w.Write([uint16]1); $w.Write([uint16]$entries.Count)
$offset = 6 + 16 * $entries.Count
foreach ($e in $entries) {
    $s = $e[0] % 256; $d = $e[1]                         # 0 stands for 256
    $w.Write([byte]$s); $w.Write([byte]$s)
    $w.Write([byte]0); $w.Write([byte]0)
    $w.Write([uint16]1); $w.Write([uint16]32)
    $w.Write([uint32]$d.Length); $w.Write([uint32]$offset)
    $offset += $d.Length
}
foreach ($e in $entries) { $w.Write($e[1]) }
$w.Flush()
[System.IO.File]::WriteAllBytes((Join-Path $PSScriptRoot 'app.ico'), $out.ToArray())
Write-Host "app.ico written ($($out.Length) bytes)"
