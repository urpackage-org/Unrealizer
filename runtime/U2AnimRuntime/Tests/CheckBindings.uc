// Test-only second mutator. Run with U2AnimMutator in a standalone match.
class CheckBindings extends Mutator;

var int Index, Attempts;
var bool bWaiting, bFiring;
var string Models[3];

function PostBeginPlay()
{
    Super.PostBeginPlay();
    SetTimer(0.6, true);
}

function bool ValidClips(xPawn P, U2AnimRules R)
{
    local int I;

    if (R.Actions.Length != 47 || R.Turns.Length != 8 || R.Idles.Length == 0)
        return false;
    for (I = 0; I < R.Actions.Length; ++I)
        if (!P.HasAnim(R.Actions[I].Clip))
            return false;
    for (I = 0; I < R.Idles.Length; ++I)
        if (!P.HasAnim(R.Idles[I].Clip))
            return false;
    for (I = 0; I < R.Turns.Length; ++I)
        if (!P.HasAnim(R.Turns[I].LeftClip) || !P.HasAnim(R.Turns[I].RightClip))
            return false;
    return true;
}

function Timer()
{
    local PlayerController PC;
    local xPawn P;
    local U2AnimDirector Director;
    local U2AnimDriver D;
    local int I;
    local CacheManager.MutatorRecord Entry;
    local name Seq;
    local float Frame, Rate;

    PC = Level.GetLocalPlayerController();
    if (++Attempts > 25)
    {
        Log("U2PROBE FAIL timeout at" @ Index);
        ConsoleCommand("quit");
        return;
    }
    if (PC == None || xPawn(PC.Pawn) == None)
        return;
    P = xPawn(PC.Pawn);
    if (!bWaiting)
    {
        if (Index == 0)
        {
            Entry = class'CacheManager'.static.GetMutatorRecord("U2AnimRuntime.U2AnimMutator");
            Log("U2PROBE cache" @ Entry.ClassName @ Entry.FriendlyName);
            if (!(Entry.ClassName ~= "U2AnimRuntime.U2AnimMutator") || Entry.FriendlyName == "")
            {
                Log("U2PROBE FAIL mutator cache");
                PC.ConsoleCommand("quit");
                return;
            }
        }
        // Reuse the local pawn. SpeciesType.Setup otherwise skips LinkMesh
        // or appends another species' taunts to a fixed 16-name table.
        P.bAlreadySetup = false;
        P.TauntAnims = class'xPawn'.default.TauntAnims;
        P.Setup(class'xUtil'.static.FindPlayerRecord(Models[Index]), true);
        Log("U2PROBE setup" @ P.Mesh @ P.Species @ P.IdleWeaponAnim);
        bWaiting = true;
        return;
    }
    foreach DynamicActors(class'U2AnimDirector', Director)
        for (I = 0; I < Director.Drivers.Length; ++I)
        {
            D = Director.Drivers[I];
            if (D == None || D.Subject != P || D.BoundMesh != P.Mesh || D.bDeleteMe ||
                !(D.Rules.MeshPath ~= (Models[Index] $ "." $ Models[Index] $ "Mesh")) ||
                D.Rules != Director.FindRules(P.Mesh) || !D.bOwnLook || D.Ground.Weight <= 0)
                continue;
            P.GetAnimParams(12, Seq, Frame, Rate);
            if (Seq == '' || Seq != D.Ground.Spec.Clip)
                continue;
            if (!bFiring)
            {
                if (!ValidClips(P, D.Rules))
                {
                    Log("U2PROBE FAIL clips" @ P.Mesh);
                    PC.ConsoleCommand("quit");
                    return;
                }
                P.StartFiring(false, true);
                bFiring = true;
                return;
            }
            if (D.Upper.Spec.Clip != 'U2_Rifle_Burst' || !D.Upper.Spec.bLoop ||
                D.Upper.Spec.bPreMasked || D.Upper.Weight <= 0)
                continue;
            Log("U2PROBE PASS" @ D.Rules.Class @ D.BoundMesh @ D.BoundSpecies
                @ Seq @ D.Ground.Weight @ D.Upper.Spec.Clip @ D.Upper.Weight
                @ D.Rules.Actions.Length @ D.Rules.LookCount);
            P.StopFiring();
            bFiring = false;
            bWaiting = false;
            ++Index;
            if (Index == 3)
                PC.ConsoleCommand("quit");
            return;
        }
    Log("U2PROBE waiting" @ P.Mesh @ P.Physics @ P.bPhysicsAnimUpdate @ P.IdleWeaponAnim);
}

defaultproperties
{
    Models(0)="MarineMedium"
    Models(1)="Aida"
    Models(2)="SkaarjLight"
}
