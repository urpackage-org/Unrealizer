// One persistent marker in the replication stream, including late joins and demos.
// Character choices can differ between viewers. Bind against the visible mesh here.
class U2AnimDirector extends ReplicationInfo;

struct MeshEntry
{
    var Mesh Model;
    var U2AnimRules Rules;
};
var array<MeshEntry> Models;
var array<U2AnimDriver> Drivers;

simulated event PostBeginPlay()
{
    Super.PostBeginPlay();
    if (Level.NetMode != NM_DedicatedServer)
        SetTimer(0.25, true);
}

simulated function U2AnimRules FindRules(Mesh Model)
{
    local int I;
    local class<U2AnimRules> RC;

    for (I = 0; I < Models.Length; ++I)
        if (Models[I].Model == Model)
            return Models[I].Rules;

    // Negative cache too. No loads, strings or dynamic array growth in pawn Tick.
    Models.Length = I + 1;
    Models[I].Model = Model;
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
