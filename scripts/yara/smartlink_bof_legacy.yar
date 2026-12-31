/*
 * Pre-hardening SmartLink Specter BOF fingerprint reference.
 *
 * Kept for purple-team regression only: after the hardening work the release
 * specter.exe is expected to score 0 on this rule. Do NOT update this file to
 * match new artifacts without bumping its name/date.
 */
rule smartlink_specter_bof_legacy_hint
{
    meta:
        author      = "smartlink"
        date        = "2026-12-31"
        description = "Plaintext Beacon/Sl API names and BOF log markers from pre-hardening Specter releases"
        scope       = "file"
    strings:
        $api1 = "BeaconDataParse" ascii
        $api2 = "BeaconDataInt" ascii
        $api3 = "BeaconPrintf" ascii
        $api4 = "BeaconInjectProcess" ascii
        $api5 = "BeaconInjectTemporaryProcess" ascii
        $api6 = "BeaconGetSpawnTo" ascii
        $api7 = "BeaconIsAdmin" ascii
        $sl1  = "SlEmitChunk" ascii
        $sl2  = "SlJobStopRequested" ascii
        $sl3  = "SlTcpListen" ascii
        $sl4  = "SlTransportSend" ascii
        $log1 = "BOF_CRASH_VEH" ascii
        $log2 = "BOF: applying relocations" ascii
    condition:
        (2 of ($api*)) or (2 of ($sl*)) or any of ($log*)
}
