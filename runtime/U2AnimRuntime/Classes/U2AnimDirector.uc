// One persistent marker in the replication stream, including late joins and demos.
// Character choices can differ between viewers. Bind against the visible mesh here.
class U2AnimDirector extends ReplicationInfo;

struct MeshEntry
{
    var Mesh Model;
    var U2AnimRules Rules;
    var float RetryAt;
};
var int MutatorCount;
var array<MeshEntry> Models;
var array<U2AnimDriver> Drivers;

simulated event PostBeginPlay()
{
    Super.PostBeginPlay();
    if (Level.NetMode != NM_DedicatedServer)
        SetTimer(0.1, true);
}

simulated function U2AnimRules FindRules(Mesh Model)
{
    local int I;
    local class<U2AnimRules> RC;

    for (I = 0; I < Models.Length; ++I)
        if (Models[I].Model == Model)
            break;

    if (I == Models.Length)
    {
        Models.Length = I + 1;
        Models[I].Model = Model;
    }
    else if (Models[I].Rules != None || Level.TimeSeconds < Models[I].RetryAt)
        return Models[I].Rules;

    // A late package load can turn a miss into a hit. Throttle stock meshes.
    Models[I].RetryAt = Level.TimeSeconds + 5.0;
    RC = class<U2AnimRules>(DynamicLoadObject(
        "U2AnimRuntime.U2AnimRules_" $ Model.Name, class'Class', true));
    if (RC != None && RC.default.MeshPath ~= string(Model))
        Models[I].Rules = new(Self) RC;
    return Models[I].Rules;
}

simulated function Timer()
{
    local Pawn P;
    local U2AnimRules R;
    local U2AnimDriver D;
    local int I;

    for (I = Drivers.Length - 1; I >= 0; --I)
        if (Drivers[I] == None || Drivers[I].bDeleteMe)
            Drivers.Remove(I, 1);

    foreach DynamicActors(class'Pawn', P)
    {
        if (P.Mesh == None || P.bDeleteMe || P.bTearOff || P.bPlayedDeath ||
            P.Health <= 0 || P.DrivenVehicle != None || !P.bPhysicsAnimUpdate ||
            (P.Physics != PHYS_Walking && P.Physics != PHYS_Falling))
            continue;

        R = FindRules(P.Mesh);
        if (R == None)
            continue;
        if (R.SpeciesPath != "" && (xPawn(P) == None ||
            !(R.SpeciesPath ~= string(xPawn(P).Species))))
            continue;

        for (I = 0; I < Drivers.Length; ++I)
            if (Drivers[I].Subject == P)
                break;
        if (I < Drivers.Length)
            continue;

        D = Spawn(class'U2AnimDriver', Self);
        if (D != None)
        {
            D.Bind(P, R);
            Drivers[Drivers.Length] = D;
        }
    }
}

simulated event Destroyed()
{
    local int I;

    for (I = 0; I < Drivers.Length; ++I)
        if (Drivers[I] != None)
            Drivers[I].Destroy();
    Super.Destroyed();
}

defaultproperties
{
    bGameRelevant=True
    bAlwaysRelevant=True
    bOnlyDirtyReplication=True
    bReplicateMovement=False
    bNetTemporary=False
    bHidden=True
    bStasis=False
    RemoteRole=ROLE_SimulatedProxy
}
