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

# Formularios de rollo como los que declaran los drivers de las térmicas. Si
# el driver los ofrece, el TPV tiene que elegirlos (ver el log de la
# autoprueba: "80mm -> Rollo 80 x 297 mm").
Add-Type -Namespace Tpv -Name Forms -MemberDefinition @'
[StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
public struct FORM_INFO_1 { public uint Flags; public string pName; public int cx; public int cy; public int left; public int top; public int right; public int bottom; }
[DllImport("winspool.drv", CharSet = CharSet.Unicode, SetLastError = true)]
public static extern bool OpenPrinter(string name, out IntPtr h, IntPtr d);
[DllImport("winspool.drv", CharSet = CharSet.Unicode, SetLastError = true)]
public static extern bool AddForm(IntPtr h, uint level, ref FORM_INFO_1 form);
[DllImport("winspool.drv", SetLastError = true)]
public static extern bool ClosePrinter(IntPtr h);
'@
foreach ($roll in @(@{ Name = 'Rollo 80 x 297 mm'; W = 80000; H = 297000 }, @{ Name = 'Rollo 58 x 297 mm'; W = 58000; H = 297000 })) {
    $h = [IntPtr]::Zero
    if ([Tpv.Forms]::OpenPrinter($null, [ref]$h, [IntPtr]::Zero)) {
        $f = New-Object Tpv.Forms+FORM_INFO_1
        $f.pName = $roll.Name; $f.cx = $roll.W; $f.cy = $roll.H; $f.right = $roll.W; $f.bottom = $roll.H
        $ok = [Tpv.Forms]::AddForm($h, 1, [ref]$f)
        Write-Host "Formulario $($roll.Name): $ok"
        [void][Tpv.Forms]::ClosePrinter($h)
    }
}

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

# La cola de impresión escribe el PDF después de aceptar el trabajo: se da por
# escrito cuando la cola de esa impresora está vacía y el fichero tiene tamaño.
# No se abre en exclusiva: el antivirus o el propio driver pueden tenerlo
# abierto un rato y eso no significa que falte nada.
foreach ($p in $printers) {
    $deadline = (Get-Date).AddSeconds(120)
    while ($true) {
        $jobs = @(Get-PrintJob -PrinterName $p.Name -ErrorAction SilentlyContinue)
        $file = Get-Item $p.File -ErrorAction SilentlyContinue
        if ($jobs.Count -eq 0 -and $file -and $file.Length -gt 0) { break }
        if ((Get-Date) -gt $deadline) {
            Write-Host "Trabajos en cola: $($jobs.Count)"
            $jobs | Format-Table Id, JobStatus, DocumentName, Size | Out-String | Write-Host
            Write-Host "Fichero: $(if ($file) { "$($file.Length) bytes" } else { 'no existe' })"
            throw "La impresora $($p.Name) no ha generado $($p.File)"
        }
        Start-Sleep -Milliseconds 500
    }
    # Un último margen para que el driver cierre el fichero.
    Start-Sleep -Seconds 1
    Write-Host "$($p.Name): $((Get-Item $p.File).Length) bytes en $($p.File)"
}
