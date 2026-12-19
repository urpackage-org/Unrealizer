class U2AnimMutator extends Mutator;

var U2AnimDirector Director;

function PostBeginPlay()
{
    local U2AnimDirector Existing;

    Super.PostBeginPlay();
    if (bDeleteMe)
        return;
    foreach DynamicActors(class'U2AnimDirector', Existing)
        if (!Existing.bDeleteMe)
        {
            Director = Existing;
            break;
        }
    if (Director == None)
        Director = Spawn(class'U2AnimDirector');
    if (Director != None)
        ++Director.MutatorCount;
}

function Destroyed()
{
    if (Director != None && --Director.MutatorCount == 0)
        Director.Destroy();
    Super.Destroyed();
}

defaultproperties
{
    bAddToServerPackages=True
    GroupName="U2AnimRuntime"
    FriendlyName="Unreal II animation runtime"
    Description="Apply Golem animation rules to registered Unreal II meshes."
}
