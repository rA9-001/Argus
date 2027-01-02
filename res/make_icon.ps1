# Draws res/app.ico from argus.svg: an eye inside a selection.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing, PresentationCore

# Each path of the drawing is the closed outline of one straight stroke. The id of its group
# says at which sizes the strokes are shown: small icons leave out the fine lines.
$strokes = foreach ($group in ([xml](Get-Content "$PSScriptRoot\argus.svg" -Raw)).svg.g) {
    foreach ($path in $group.path) {
        $points = [Drawing.PointF[]]@($path.d.Trim('M', 'Z') -split 'L' | ForEach-Object {
            $x, $y = [float[]](-split $_)
            New-Object Drawing.PointF $x, $y
        })
        [pscustomobject]@{ Group = $group.id; Points = $points }
    }
}

$palette = New-Object Windows.Media.Imaging.BitmapPalette (, [Windows.Media.Color[]]@(
    foreach ($i in 0..7) { [Windows.Media.Color]::FromArgb($i * 255 / 7, 23, 24, 29) }
    foreach ($i in 1..8) { [Windows.Media.Color]::FromRgb(23 + 29 * $i, 24 + 28.875 * $i, 29 + 28.25 * $i) }
))

$images = foreach ($size in 16, 20, 24, 32, 40, 48, 64, 256) {
    $bitmap = New-Object Drawing.Bitmap $size, $size
    $g = [Drawing.Graphics]::FromImage($bitmap)
    $g.SmoothingMode = 'AntiAlias'
    $g.PixelOffsetMode = 'HighQuality'

    # A dark tile, so that the drawing stands out on every background.
    $corner = 0.4 * $size
    $edge = $size - $corner
    $tile = New-Object Drawing.Drawing2D.GraphicsPath
    $tile.AddArc(0, 0, $corner, $corner, 180, 90)
    $tile.AddArc($edge, 0, $corner, $corner, 270, 90)
    $tile.AddArc($edge, $edge, $corner, $corner, 0, 90)
    $tile.AddArc(0, $edge, $corner, $corner, 90, 90)
    $tile.CloseFigure()
    $g.FillPath((New-Object Drawing.SolidBrush ([Drawing.Color]::FromArgb(23, 24, 29))), $tile)

    # Below 48 pixels the strokes are thicker and as large as the tile allows.
    $shown = @($strokes | Where-Object {
        $from, $limit = $_.Group -split '(?<=[a-z])(?=\d)'
        if ($from -eq 'from') { $size -ge $limit } else { $size -le $limit }
    })
    $zoom = $size / 512
    $pen = New-Object Drawing.Pen ([Drawing.Color]::White), $(if ($size -le 64) { 5 } else { 1.5 })
    if ($size -lt 48) {
        $x = $shown.Points | Measure-Object X -Minimum -Maximum
        $y = $shown.Points | Measure-Object Y -Minimum -Maximum
        $zoom = 0.84 * $size / [Math]::Max($x.Maximum - $x.Minimum, $y.Maximum - $y.Minimum)
        $pen.Width = (0.7 + 0.0375 * $size) / $zoom - 9
        $g.TranslateTransform($size / 2, $size / 2)
        $g.ScaleTransform($zoom, $zoom)
        $g.TranslateTransform(-($x.Minimum + $x.Maximum) / 2, -($y.Minimum + $y.Maximum) / 2)
    } else {
        $g.ScaleTransform($zoom, $zoom)
    }
    foreach ($stroke in $shown) {
        $g.FillPolygon([Drawing.Brushes]::White, $stroke.Points)
        $g.DrawPolygon($pen, $stroke.Points)
    }

    $area = New-Object Drawing.Rectangle 0, 0, $size, $size
    $data = $bitmap.LockBits($area, 'ReadOnly', 'Format32bppArgb')
    $pixels = New-Object byte[] (4 * $size * $size)
    [Runtime.InteropServices.Marshal]::Copy($data.Scan0, $pixels, 0, $pixels.Length)
    $bitmap.UnlockBits($data)
    $g.Dispose(); $bitmap.Dispose()

    $out = New-Object IO.MemoryStream
    # The tray shows the small images. They are plain pixels: for a PNG, Windows would load its
    # image codecs into the program and keep them in memory.
    if ($size -le 32) {
        $plain = New-Object IO.BinaryWriter $out
        $plain.Write([int]40); $plain.Write([int]$size); $plain.Write([int](2 * $size))
        $plain.Write([int16]1); $plain.Write([int16]32)
        $plain.Write((New-Object byte[] 24))
        foreach ($y in ($size - 1)..0) { $plain.Write($pixels, 4 * $size * $y, 4 * $size) }
        # The mask for displays without transparency, one bit per pixel in rows of 32.
        $plain.Write((New-Object byte[] ([Math]::Ceiling($size / 32) * 4 * $size)))
        , @($size, $out.ToArray())
        continue
    }

    # Two colours and their soft edges: sixteen shades are plenty and save half the file.
    $packed = New-Object byte[] ($size * $size / 2)
    for ($i = 0; $i -lt $size * $size; $i++) {
        $green, $alpha = $pixels[4 * $i + 1], $pixels[4 * $i + 3]
        $shade = if ($alpha -lt 255) { $alpha / 255 * 7 } else { 7 + [Math]::Max(0, $green - 24) / 231 * 8 }
        $packed[$i -shr 1] += [int]$shade -shl $(if ($i % 2) { 0 } else { 4 })
    }
    $png = New-Object Windows.Media.Imaging.PngBitmapEncoder
    $png.Frames.Add([Windows.Media.Imaging.BitmapFrame]::Create(
        [Windows.Media.Imaging.BitmapSource]::Create(
            $size, $size, 96, 96, [Windows.Media.PixelFormats]::Indexed4, $palette, $packed, $size / 2)))
    $png.Save($out)
    , @($size, $out.ToArray())
}

$file = New-Object IO.BinaryWriter ([IO.File]::Create("$PSScriptRoot\app.ico"))
$file.Write([uint16]0); $file.Write([uint16]1); $file.Write([uint16]$images.Count)
$offset = 6 + 16 * $images.Count
foreach ($image in $images) {
    $size, $data = $image
    $file.Write([byte]($size % 256)); $file.Write([byte]($size % 256))
    $file.Write([byte]0); $file.Write([byte]0)
    $file.Write([uint16]1); $file.Write([uint16]32)
    $file.Write([uint32]$data.Length); $file.Write([uint32]$offset)
    $offset += $data.Length
}
foreach ($image in $images) { $file.Write([byte[]]$image[1]) }
$file.Close()
