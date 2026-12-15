# Build a month-length almanac from calendar date observations available
# with PowerShell 7 and Node.js (ICU 77.1, full data). No calendar object, API call or executable code is
# included in the table. The Rust runtime uses this data offline.
$ErrorActionPreference = "Stop"
$project = Split-Path -Parent $PSScriptRoot
$output = Join-Path $project "crates/ferrum_js/src/intl/dates/lunar.bin"
$buffer = [System.IO.MemoryStream]::new()
$writer = [System.IO.BinaryWriter]::new($buffer)
$epoch = [DateTime]::new(1970, 1, 1)

$more = & node (Join-Path $PSScriptRoot "calendar_observations.mjs") | ConvertFrom-Json
if ($LASTEXITCODE -ne 0 -or $more.initial.Count -ne 2 -or $more.umalqura.Count -ne 301) {
    throw "Failed to extract calendar observations from Node.js"
}
function Write-AlmanacRow([object]$Record) {
    $writer.Write([int]$Record.epoch)
    $writer.Write([byte]$Record.leap)
    $writer.Write([byte[]]$Record.lengths)
}
function Write-CalendarObservations([Globalization.Calendar]$Calendar, [int]$First, [int]$Last, [object[]]$Prefix = @()) {
    $writer.Write([int]($First - $Prefix.Count))
    $writer.Write([int]($Last - $First + 1 + $Prefix.Count))
    foreach ($observation in $Prefix) { Write-AlmanacRow $observation }
    for ($year = $First; $year -le $Last; $year++) {
        $newYear = $Calendar.ToDateTime($year, 1, 1, 0, 0, 0, 0)
        $writer.Write([int]($newYear - $epoch).TotalDays)
        $writer.Write([byte]$Calendar.GetLeapMonth($year))
        $months = $Calendar.GetMonthsInYear($year)
        for ($month = 1; $month -le 13; $month++) {
            $days = if ($month -le $months) { $Calendar.GetDaysInMonth($year, $month) } else { 0 }
            $writer.Write([byte]$days)
        }
    }
}

try {
    Write-CalendarObservations ([Globalization.ChineseLunisolarCalendar]::new()) 1901 2100 $more.initial
    Write-CalendarObservations ([Globalization.KoreanLunisolarCalendar]::new()) 1392 2050
    $writer.Write([int]1300)
    $writer.Write([int]301)
    foreach ($observation in $more.umalqura) { Write-AlmanacRow $observation }
    Write-CalendarObservations ([Globalization.PersianCalendar]::new()) 1000 2000
    $writer.Flush()
    [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($output))
    [IO.File]::WriteAllBytes($output, $buffer.ToArray())
    Get-FileHash -LiteralPath $output -Algorithm SHA256
} finally {
    $writer.Dispose()
    $buffer.Dispose()
}
