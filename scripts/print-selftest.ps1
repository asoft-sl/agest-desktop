# Autoprueba de impresión en Windows.
#
# Crea dos impresoras con el driver "Microsoft Print To PDF" que, en vez de
# preguntar dónde guardar, escriben en un fichero (un puerto local con la ruta
# del PDF). Ejecuta el TPV en modo autoprueba, que imprime un ticket de venta
# (80 mm) y una comanda (58 mm) por el mismo camino que el TPV real, y deja los
# PDF que ha recibido la cola de impresión de Windows para comprobarlos.
param(
    [Parameter(Mandatory = $true)][string]$Exe,
    [string]$OutDir = (Join-Path $env:RUNNER_TEMP 'tpv-print')
)

$ErrorActionPreference = 'Stop'
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

$printers = @(
    @{ Name = 'TPV Ticket';  File = (Join-Path $OutDir 'ticket.pdf') },
    @{ Name = 'TPV Comanda'; File = (Join-Path $OutDir 'comanda.pdf') },
    @{ Name = 'TPV Formulario'; File = (Join-Path $OutDir 'form.pdf') }
)

Get-Service Spooler | Format-Table -AutoSize | Out-String | Write-Host

foreach ($p in $printers) {
    Remove-Item $p.File -ErrorAction SilentlyContinue
    if (-not (Get-PrinterPort -Name $p.File -ErrorAction SilentlyContinue)) {
        Add-PrinterPort -Name $p.File
    }
    if (-not (Get-Printer -Name $p.Name -ErrorAction SilentlyContinue)) {
        Add-Printer -Name $p.Name -DriverName 'Microsoft Print To PDF' -PortName $p.File
    }
}
Get-Printer | Format-Table Name, DriverName, PortName -AutoSize | Out-String -Width 200 | Write-Host

$report = Join-Path $OutDir 'report.json'
Remove-Item $report -ErrorAction SilentlyContinue

$args = @('--selftest', '"TPV Ticket"', '--selftest-comanda', '"TPV Comanda"', '--selftest-form', '"TPV Formulario"', '--selftest-out', "`"$report`"")
$proc = Start-Process -FilePath $Exe -ArgumentList $args -PassThru
if (-not $proc.WaitForExit(180000)) {
    $proc | Stop-Process -Force
    throw 'La autoprueba no ha terminado en 3 minutos'
}

if (Test-Path $report) {
    Get-Content $report -Raw | Write-Host
} else {
    Write-Host 'La autoprueba no ha dejado informe'
}
if ($proc.ExitCode -ne 0) {
    throw "La autoprueba ha fallado (código $($proc.ExitCode))"
}

# La cola de impresión escribe el PDF después de aceptar el trabajo: se espera
# a que los dos ficheros existan y no estén abiertos.
$deadline = (Get-Date).AddSeconds(90)
foreach ($p in $printers) {
    while ($true) {
        $ready = $false
        if (Test-Path $p.File) {
            try {
                $s = [System.IO.File]::Open($p.File, 'Open', 'Read', 'None')
                $ready = $s.Length -gt 0
                $s.Close()
            } catch { }
        }
        if ($ready) { break }
        if ((Get-Date) -gt $deadline) {
            Get-PrintJob -PrinterName $p.Name -ErrorAction SilentlyContinue | Format-Table | Out-String | Write-Host
            throw "La impresora $($p.Name) no ha generado $($p.File)"
        }
        Start-Sleep -Milliseconds 500
    }
    Write-Host "$($p.Name): $((Get-Item $p.File).Length) bytes en $($p.File)"
}
