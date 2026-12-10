# Probe NTFS on the system volume and on one disposable 512 MiB VHDX.
param(
    [Parameter(Mandatory = $true)][string]$Scratch,
    [Parameter(Mandatory = $true)][string]$OutputDir
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
$Probe = Join-Path $PSScriptRoot 'os_probe.py'
$Failed = $false
$Scratch = [IO.Path]::GetFullPath($Scratch)
$OutputDir = [IO.Path]::GetFullPath($OutputDir)
[void][IO.Directory]::CreateDirectory($OutputDir)

function Save-Probe([string]$Profile, [string]$Mount, [string]$Unavailable) {
    $Arguments = @($Probe, '--profile', $Profile, '--output', (Join-Path $OutputDir "$Profile.json"))
    if ($Unavailable) {
        $Arguments += @('--unavailable', $Unavailable)
    } else {
        $Arguments += @('--mount', $Mount)
    }
    & python @Arguments > $null 2>&1
    if ($LASTEXITCODE -ne 0) { throw 'Probe did not complete.' }
}

function Invoke-LabDiskPart([string]$Script, [string[]]$Lines) {
    [IO.File]::WriteAllLines($Script, ($Lines + 'exit'), [Text.Encoding]::ASCII)
    & diskpart.exe /s $Script > $null 2>&1
    if ($LASTEXITCODE -ne 0) { throw 'DiskPart did not complete.' }
}

function Get-ImageSelection([string]$Image) {
    # DiskPart reads an ASCII script. Reject paths it cannot represent.
    if ($Image -match '[^\x20-\x7e]|"') { throw 'Unsupported DiskPart image path.' }
    return "select vdisk file=`"$Image`""
}

function New-LabVhd([string]$Image, [string]$Script) {
    if ((Get-Command New-VHD -ErrorAction SilentlyContinue) -and
        (Get-Command Mount-VHD -ErrorAction SilentlyContinue)) {
        try {
            New-VHD -Path $Image -Dynamic -SizeBytes 512MB | Out-Null
            Mount-VHD -Path $Image | Out-Null
            return
        } catch {
            if (Test-Path -LiteralPath $Image) {
                Remove-LabVhd $Image $Script
            }
        }
    }

    # DiskPart only creates/selects the exact new image file. It never
    # selects a numbered disk, formats a volume, or modifies a host disk.
    $Select = Get-ImageSelection $Image
    Invoke-LabDiskPart $Script @("create vdisk file=`"$Image`" maximum=512 type=expandable",
                                $Select, 'attach vdisk')
}

function Remove-LabVhd([string]$Image, [string]$Script) {
    if (-not (Test-Path -LiteralPath $Image)) { return }
    $Mounted = Get-DiskImage -ImagePath $Image
    if ($Mounted.Attached) {
        try {
            Dismount-DiskImage -ImagePath $Image | Out-Null
        } catch {
            Invoke-LabDiskPart $Script @((Get-ImageSelection $Image), 'detach vdisk')
        }
    }
    if ((Get-DiskImage -ImagePath $Image).Attached) { throw 'Image still mounted.' }
    Remove-Item -LiteralPath $Image
}

Save-Probe 'refs-dev-drive' '' 'unsupported source' # Dev Drive needs at least 50 GB.

try {
    $Drive = $env:SystemDrive.TrimEnd(':')
    $SystemRoot = "$($env:SystemDrive)\"
    $SystemVolume = Get-Volume -DriveLetter $Drive
    if ($SystemVolume.FileSystem -ne 'NTFS') {
        Save-Probe 'ntfs-system' '' 'unsupported source'
    } else {
        $LocalTemp = Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) 'Temp'
        $ProbeParent = @($Scratch, [IO.Path]::GetTempPath(), $LocalTemp) |
            Where-Object {
                if ([IO.Path]::GetPathRoot($_) -ine $SystemRoot -or
                    -not (Test-Path -LiteralPath $_ -PathType Container)) { return $false }
                $CandidateVolume = Get-Volume -FilePath $_ -ErrorAction SilentlyContinue
                $null -ne $CandidateVolume -and $CandidateVolume.UniqueId -eq $SystemVolume.UniqueId
            } | Select-Object -First 1
        if ($ProbeParent) {
            Save-Probe 'ntfs-system' $ProbeParent ''
        } else {
            Save-Probe 'ntfs-system' '' 'permission restricted'
        }
    }
} catch {
    $Failed = $true
    [Console]::Error.WriteLine('System-volume probe did not complete. See the sanitized artifact.')
}

$Identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$Principal = [Security.Principal.WindowsPrincipal]::new($Identity)
if (-not $Principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Save-Probe 'ntfs-vhdx' '' 'permission restricted'
} else {
    $Work = Join-Path $Scratch ('dirt-vhdx-' + [Guid]::NewGuid().ToString('N'))
    [void][IO.Directory]::CreateDirectory($Work)
    $Image = Join-Path $Work 'probe.vhdx'
    $Script = Join-Path $Work 'diskpart.txt'
    try {
        New-LabVhd $Image $Script
        # Resolve the disk through the exact disposable image, then require
        # a single attached, uninitialized disk within the experiment cap.
        $DiskImage = Get-DiskImage -ImagePath $Image
        if (-not $DiskImage.Attached) { throw 'Image was not mounted.' }
        $Disks = @($DiskImage | Get-Disk)
        if ($Disks.Count -ne 1 -or $Disks[0].Size -gt 512MB -or $Disks[0].PartitionStyle -ne 'RAW' -or
            $Disks[0].IsBoot -or $Disks[0].IsSystem) {
            throw 'Unexpected image disk.'
        }
        $Disk = Initialize-Disk -InputObject $Disks[0] -PartitionStyle GPT -PassThru
        $Partition = $Disk | New-Partition -UseMaximumSize -AssignDriveLetter
        $Volume = Format-Volume -Partition $Partition -FileSystem NTFS -NewFileSystemLabel 'dirt-probe' -Confirm:$false
        if ($Volume.FileSystem -ne 'NTFS' -or $Partition.DriveLetter -notmatch '^[A-Z]$') {
            throw 'Expected an assigned NTFS volume.'
        }
        Save-Probe 'ntfs-vhdx' "$($Partition.DriveLetter):\" ''
    } catch {
        $Failed = $true
        [Console]::Error.WriteLine('NTFS image probe did not complete. See the sanitized artifact.')
        $Path = Join-Path $OutputDir 'ntfs-vhdx.json'
        if (-not (Test-Path -LiteralPath $Path)) {
            Save-Probe 'ntfs-vhdx' '' 'unsupported source'
        }
    } finally {
        try {
            Remove-LabVhd $Image $Script
            if (Test-Path -LiteralPath $Script) { Remove-Item -LiteralPath $Script }
            [IO.Directory]::Delete($Work, $false)
        } catch {
            $Failed = $true
            [Console]::Error.WriteLine('NTFS image cleanup failed.')
        }
    }
}

if ($Failed) { exit 1 }
