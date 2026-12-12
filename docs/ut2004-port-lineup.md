# Unrealizer ports vs release packs

> **Still in testing.** These numbers come from automated checks on a small set of characters. Ports can still have problems the checks don't catch.

Each row is one porting-checklist item; status from `portcheck check`, one character per run.
Measured items (scale, ground, weapons, vehicles, timing, team skins; same status is ranked by the measured gap to stock): port better 43, release better 0, same 17.


## UT99SoldierSB vs ut99: Malcom

| item | port | release pack |
|---|---|---|
| scale | **pass** Idle height 89.3 UU; stock range 84.9-106.0 UU. | **pass** Idle height 94.5 UU; stock range 84.9-106.0 UU. |
| ground | **pass** Idle feet 0.2 UU above the stock floor. Worst anim: TurnL is 1.7 UU off stock (lowest point or average footing). | **warn** Idle feet 3.4 UU below the stock floor. Worst anim: RunL is 8.8 UU off stock (lowest point or average footing). |
| weapons | **review** Gun hand sits up to 0% of height from stock, support hand up to 0% from its stock place on the gun (worst: Idle_Biggun). Gun direction comes from socket coords: check the renders or a live run. | **fail** Gun hand sits up to 22% of height from stock, support hand up to 27% from its stock place on the gun (worst: Biggun_Aimed). Gun direction comes from socket coords: check the renders or a live run. |
| vehicles | **pass** Seat pose (Vehicle_Driving) is 1.1% of height from stock on average (worst frame); worst joint rknee. | **pass** Seat pose (Vehicle_Driving) is 2.8% of height from stock on average (worst frame); worst joint rfoot. |
| timing | **pass** 57 pack animations compared. Feet slide in 0 of the movement loops; 0 gameplay one-shots differ from stock length by more than 10%. | **fail** 80 pack animations compared. Feet slide in 9 of the movement loops; 15 gameplay one-shots differ from stock length by more than 10%. 12 anims lack stock notifies (footstep or sound events). |
| team_skins | **pass** Body skin has 4 of 4 team colours (red, blue, green, gold). | **pass** Body skin has 4 of 4 team colours (red, blue, green, gold). |
| materials | **review** Look at the Blender renders next to the source art; numbers list each skin's material chain and size. | **review** Look at the Blender renders next to the source art; numbers list each skin's material chain and size. |
| utcomp | **pass** Skins are plain textures, which UTComp's bright skins can use directly. | **pass** Skins are plain textures, which UTComp's bright skins can use directly. |
| sound | **pass** Median -10.5 dBFS vs stock death -10.4 dBFS (-0.2 dB); 0 of 5 clips off by more than 4 dB. / Median -9.9 dBFS vs stock pain -9.8 dBFS (-0.2 dB); 0 of 2 clips off by more than 4 dB. / Median -9.9 dBFS vs stock pain -9.8 d | **fail** Median -10.6 dBFS vs stock step -19.6 dBFS (+9.0 dB); 1 of 1 clips off by more than 4 dB. / Median -10.7 dBFS vs stock gib -14.4 dBFS (+3.7 dB); 0 of 4 clips off by more than 4 dB. / Median -10.7 dBFS vs stock death -10. |
| roster | **pass** Mesh, skins, portrait, species and voice all resolve. | **pass** Mesh, skins, portrait, species and voice all resolve. |
| modes | **review** Needs in-game screenshots of every game mode for Jared (add a `live.modes` command to automate). | **review** Needs in-game screenshots of every game mode for Jared (add a `live.modes` command to automate). |
| blender | **fail** No Blender renders yet. Run `portcheck render` first, then look at them before any in-game test. | **fail** No Blender renders yet. Run `portcheck render` first, then look at them before any in-game test. |

## UT99PS2MaleSB vs ut99: Malcom

_PS2 male mesh with the Soldier skins._

| item | port | release pack |
|---|---|---|
| scale | **pass** Idle height 89.4 UU; stock range 84.9-106.0 UU. | **pass** Idle height 94.5 UU; stock range 84.9-106.0 UU. |
| ground | **pass** Idle feet 0.2 UU above the stock floor. Worst anim: TurnL is 1.2 UU off stock (lowest point or average footing). | **warn** Idle feet 3.4 UU below the stock floor. Worst anim: RunL is 8.8 UU off stock (lowest point or average footing). |
| weapons | **review** Gun hand sits up to 0% of height from stock, support hand up to 0% from its stock place on the gun (worst: Idle_Biggun). Gun direction comes from socket coords: check the renders or a live run. | **fail** Gun hand sits up to 22% of height from stock, support hand up to 27% from its stock place on the gun (worst: Biggun_Aimed). Gun direction comes from socket coords: check the renders or a live run. |
| vehicles | **pass** Seat pose (Vehicle_Driving) is 1.1% of height from stock on average (worst frame); worst joint rknee. | **pass** Seat pose (Vehicle_Driving) is 2.8% of height from stock on average (worst frame); worst joint rfoot. |
| timing | **pass** 57 pack animations compared. Feet slide in 0 of the movement loops; 0 gameplay one-shots differ from stock length by more than 10%. | **fail** 80 pack animations compared. Feet slide in 9 of the movement loops; 15 gameplay one-shots differ from stock length by more than 10%. 12 anims lack stock notifies (footstep or sound events). |
| team_skins | **pass** Body skin has 4 of 4 team colours (red, blue, green, gold). | **pass** Body skin has 4 of 4 team colours (red, blue, green, gold). |
| materials | **review** Look at the Blender renders next to the source art; numbers list each skin's material chain and size. | **review** Look at the Blender renders next to the source art; numbers list each skin's material chain and size. |
| utcomp | **pass** Skins are plain textures, which UTComp's bright skins can use directly. | **pass** Skins are plain textures, which UTComp's bright skins can use directly. |
| sound | **pass** Median -10.5 dBFS vs stock death -10.4 dBFS (-0.2 dB); 0 of 5 clips off by more than 4 dB. / Median -9.9 dBFS vs stock pain -9.8 dBFS (-0.2 dB); 0 of 2 clips off by more than 4 dB. / Median -9.9 dBFS vs stock pain -9.8 d | **fail** Median -10.6 dBFS vs stock step -19.6 dBFS (+9.0 dB); 1 of 1 clips off by more than 4 dB. / Median -10.7 dBFS vs stock gib -14.4 dBFS (+3.7 dB); 0 of 4 clips off by more than 4 dB. / Median -10.7 dBFS vs stock death -10. |
| roster | **pass** Mesh, skins, portrait, species and voice all resolve. | **pass** Mesh, skins, portrait, species and voice all resolve. |
| modes | **review** Needs in-game screenshots of every game mode for Jared (add a `live.modes` command to automate). | **review** Needs in-game screenshots of every game mode for Jared (add a `live.modes` command to automate). |
| blender | **fail** No Blender renders yet. Run `portcheck render` first, then look at them before any in-game test. | **fail** No Blender renders yet. Run `portcheck render` first, then look at them before any in-game test. |

## UT99SGirlSB vs ut99: Lauren_UT99

| item | port | release pack |
|---|---|---|
| scale | **pass** Idle height 92.9 UU; stock range 84.9-106.0 UU. | **pass** Idle height 95.5 UU; stock range 84.9-106.0 UU. |
| ground | **pass** Idle feet 1.1 UU below the stock floor. Worst anim: TurnL is 1.1 UU off stock (lowest point or average footing). | **warn** Idle feet 2.2 UU below the stock floor. Worst anim: TurnL is 1.5 UU off stock (lowest point or average footing). |
| weapons | **review** Gun hand sits up to 0% of height from stock, support hand up to 0% from its stock place on the gun (worst: Idle_Biggun). Gun direction comes from socket coords: check the renders or a live run. | **review** Gun hand sits up to 5% of height from stock, support hand up to 4% from its stock place on the gun (worst: Crouch_Aimed). Gun direction comes from socket coords: check the renders or a live run. |
| vehicles | **pass** Seat pose (Vehicle_Driving) is 0.8% of height from stock on average (worst frame); worst joint rfoot. | **pass** Seat pose (Vehicle_Driving) is 5.1% of height from stock on average (worst frame); worst joint lfoot. |
| timing | **pass** 57 pack animations compared. Feet slide in 0 of the movement loops; 0 gameplay one-shots differ from stock length by more than 10%. | **warn** 84 pack animations compared. Feet slide in 2 of the movement loops; 0 gameplay one-shots differ from stock length by more than 10%. 12 anims lack stock notifies (footstep or sound events). |
| team_skins | **pass** Body skin has 4 of 4 team colours (red, blue, green, gold). | **pass** Body skin has 4 of 4 team colours (red, blue, green, gold). |
| materials | **review** Look at the Blender renders next to the source art; numbers list each skin's material chain and size. | **review** Look at the Blender renders next to the source art; numbers list each skin's material chain and size. |
| utcomp | **pass** Skins are plain textures, which UTComp's bright skins can use directly. | **pass** Skins are plain textures, which UTComp's bright skins can use directly. |
| sound | **pass** Median -10.6 dBFS vs stock death -10.4 dBFS (-0.2 dB); 0 of 6 clips off by more than 4 dB. / Median -9.9 dBFS vs stock pain -9.8 dBFS (-0.2 dB); 0 of 2 clips off by more than 4 dB. / Median -9.9 dBFS vs stock pain -9.8 d | **fail** Median -10.6 dBFS vs stock step -19.6 dBFS (+9.0 dB); 1 of 1 clips off by more than 4 dB. / Median -10.7 dBFS vs stock gib -14.4 dBFS (+3.7 dB); 0 of 4 clips off by more than 4 dB. / Median -10.7 dBFS vs stock death -10. |
| roster | **pass** Mesh, skins, portrait, species and voice all resolve. | **pass** Mesh, skins, portrait, species and voice all resolve. |
| modes | **review** Needs in-game screenshots of every game mode for Jared (add a `live.modes` command to automate). | **review** Needs in-game screenshots of every game mode for Jared (add a `live.modes` command to automate). |
| blender | **fail** No Blender renders yet. Run `portcheck render` first, then look at them before any in-game test. | **fail** No Blender renders yet. Run `portcheck render` first, then look at them before any in-game test. |

## UT99CommandoSB vs ut99: Blake

| item | port | release pack |
|---|---|---|
| scale | **pass** Idle height 89.1 UU; stock range 84.9-106.0 UU. | **warn** Idle height 107.6 UU; stock range 84.9-106.0 UU. Taller than every stock character: needs Jared's visual OK. |
| ground | **pass** Idle feet 0.2 UU above the stock floor. Worst anim: RunF is 1.7 UU off stock (lowest point or average footing). | **warn** Idle feet 3.5 UU below the stock floor. Worst anim: RunL is 8.0 UU off stock (lowest point or average footing). |
| weapons | **review** Gun hand sits up to 0% of height from stock, support hand up to 0% from its stock place on the gun (worst: Biggun_Burst). Gun direction comes from socket coords: check the renders or a live run. | **fail** Gun hand sits up to 22% of height from stock, support hand up to 26% from its stock place on the gun (worst: Biggun_Aimed). Gun direction comes from socket coords: check the renders or a live run. |
| vehicles | **pass** Seat pose (Vehicle_Driving) is 1.8% of height from stock on average (worst frame); worst joint rknee. | **pass** Seat pose (Vehicle_Driving) is 3.6% of height from stock on average (worst frame); worst joint rfoot. |
| timing | **pass** 57 pack animations compared. Feet slide in 0 of the movement loops; 0 gameplay one-shots differ from stock length by more than 10%. | **fail** 80 pack animations compared. Feet slide in 10 of the movement loops; 15 gameplay one-shots differ from stock length by more than 10%. 12 anims lack stock notifies (footstep or sound events). |
| team_skins | **pass** Body skin has 4 of 4 team colours (red, blue, green, gold). | **pass** Body skin has 4 of 4 team colours (red, blue, green, gold). |
| materials | **review** Look at the Blender renders next to the source art; numbers list each skin's material chain and size. | **review** Look at the Blender renders next to the source art; numbers list each skin's material chain and size. |
| utcomp | **pass** Skins are plain textures, which UTComp's bright skins can use directly. | **pass** Skins are plain textures, which UTComp's bright skins can use directly. |
| sound | **pass** Median -10.5 dBFS vs stock death -10.4 dBFS (-0.2 dB); 0 of 5 clips off by more than 4 dB. / Median -9.9 dBFS vs stock pain -9.8 dBFS (-0.2 dB); 0 of 2 clips off by more than 4 dB. / Median -9.9 dBFS vs stock pain -9.8 d | **fail** Median -10.6 dBFS vs stock step -19.6 dBFS (+9.0 dB); 1 of 1 clips off by more than 4 dB. / Median -10.7 dBFS vs stock gib -14.4 dBFS (+3.7 dB); 0 of 4 clips off by more than 4 dB. / Median -10.7 dBFS vs stock death -10. |
| roster | **pass** Mesh, skins, portrait, species and voice all resolve. | **pass** Mesh, skins, portrait, species and voice all resolve. |
| modes | **review** Needs in-game screenshots of every game mode for Jared (add a `live.modes` command to automate). | **review** Needs in-game screenshots of every game mode for Jared (add a `live.modes` command to automate). |
| blender | **fail** No Blender renders yet. Run `portcheck render` first, then look at them before any in-game test. | **fail** No Blender renders yet. Run `portcheck render` first, then look at them before any in-game test. |

## UT99FCommandoSB vs ut99: Ivana

| item | port | release pack |
|---|---|---|
| scale | **pass** Idle height 92.4 UU; stock range 84.9-106.0 UU. | **pass** Idle height 103.0 UU; stock range 84.9-106.0 UU. |
| ground | **pass** Idle feet 1.1 UU below the stock floor. Worst anim: RunB is 1.5 UU off stock (lowest point or average footing). | **warn** Idle feet 2.5 UU below the stock floor. Worst anim: TurnL is 2.0 UU off stock (lowest point or average footing). |
| weapons | **review** Gun hand sits up to 0% of height from stock, support hand up to 0% from its stock place on the gun (worst: Idle_Biggun). Gun direction comes from socket coords: check the renders or a live run. | **review** Gun hand sits up to 5% of height from stock, support hand up to 4% from its stock place on the gun (worst: Crouch_Aimed). Gun direction comes from socket coords: check the renders or a live run. |
| vehicles | **pass** Seat pose (Vehicle_Driving) is 0.2% of height from stock on average (worst frame); worst joint lfoot. | **pass** Seat pose (Vehicle_Driving) is 5.1% of height from stock on average (worst frame); worst joint lfoot. |
| timing | **pass** 57 pack animations compared. Feet slide in 0 of the movement loops; 0 gameplay one-shots differ from stock length by more than 10%. | **warn** 84 pack animations compared. Feet slide in 2 of the movement loops; 0 gameplay one-shots differ from stock length by more than 10%. 12 anims lack stock notifies (footstep or sound events). |
| team_skins | **pass** Body skin has 4 of 4 team colours (red, blue, green, gold). | **pass** Body skin has 4 of 4 team colours (red, blue, green, gold). |
| materials | **review** Look at the Blender renders next to the source art; numbers list each skin's material chain and size. | **review** Look at the Blender renders next to the source art; numbers list each skin's material chain and size. |
| utcomp | **pass** Skins are plain textures, which UTComp's bright skins can use directly. | **pass** Skins are plain textures, which UTComp's bright skins can use directly. |
| sound | **pass** Median -10.6 dBFS vs stock death -10.4 dBFS (-0.2 dB); 0 of 6 clips off by more than 4 dB. / Median -9.9 dBFS vs stock pain -9.8 dBFS (-0.2 dB); 0 of 2 clips off by more than 4 dB. / Median -9.9 dBFS vs stock pain -9.8 d | **fail** Median -10.6 dBFS vs stock step -19.6 dBFS (+9.0 dB); 1 of 1 clips off by more than 4 dB. / Median -10.7 dBFS vs stock gib -14.4 dBFS (+3.7 dB); 0 of 4 clips off by more than 4 dB. / Median -10.7 dBFS vs stock death -10. |
| roster | **pass** Mesh, skins, portrait, species and voice all resolve. | **pass** Mesh, skins, portrait, species and voice all resolve. |
| modes | **review** Needs in-game screenshots of every game mode for Jared (add a `live.modes` command to automate). | **review** Needs in-game screenshots of every game mode for Jared (add a `live.modes` command to automate). |
| blender | **fail** No Blender renders yet. Run `portcheck render` first, then look at them before any in-game test. | **fail** No Blender renders yet. Run `portcheck render` first, then look at them before any in-game test. |

## XanBossSB vs ut99: XanMkI

_port is the UT3 Xan Mk I; the pack's is the UT99 Boss._

| item | port | release pack |
|---|---|---|
| scale | **pass** Idle height 85.0 UU; stock range 84.9-106.0 UU. | **pass** Idle height 90.3 UU; stock range 84.9-106.0 UU. |
| ground | **pass** Idle feet 0.1 UU above the stock floor. Worst anim: WalkF is 2.1 UU off stock (lowest point or average footing). | **pass** Idle feet 0.4 UU above the stock floor. Worst anim: RunR is 4.8 UU off stock (lowest point or average footing). |
| weapons | **review** Gun hand sits up to 0% of height from stock, support hand up to 0% from its stock place on the gun (worst: Idle_Rifle). Gun direction comes from socket coords: check the renders or a live run. | **fail** Gun hand sits up to 16% of height from stock, support hand up to 23% from its stock place on the gun (worst: Rifle_Aimed). Gun direction comes from socket coords: check the renders or a live run. |
| vehicles | **pass** Seat pose (Vehicle_Driving) is 1.9% of height from stock on average (worst frame); worst joint rfoot. | **warn** Seat pose (Vehicle_Driving) is 11.1% of height from stock on average (worst frame); worst joint lfoot. |
| timing | **pass** 52 pack animations compared. Feet slide in 0 of the movement loops; 0 gameplay one-shots differ from stock length by more than 10%. | **fail** 84 pack animations compared. Feet slide in 12 of the movement loops; 1 gameplay one-shots differ from stock length by more than 10%. 12 anims lack stock notifies (footstep or sound events). |
| team_skins | **pass** Body skin has 4 of 4 team colours (red, blue, green, gold). | **pass** Body skin has 4 of 4 team colours (red, blue, green, gold). |
| materials | **review** Look at the Blender renders next to the source art; numbers list each skin's material chain and size. | **review** Look at the Blender renders next to the source art; numbers list each skin's material chain and size. |
| utcomp | **pass** Skins are plain textures, which UTComp's bright skins can use directly. | **pass** Skins are plain textures, which UTComp's bright skins can use directly. |
| sound | **pass** Median -10.6 dBFS vs stock death -10.4 dBFS (-0.2 dB); 0 of 3 clips off by more than 4 dB. / Median -10.1 dBFS vs stock jump -10.0 dBFS (-0.2 dB); 0 of 1 clips off by more than 4 dB. / Median -10.0 dBFS vs stock jump -10 | **fail** Median -10.6 dBFS vs stock step -19.6 dBFS (+9.0 dB); 1 of 1 clips off by more than 4 dB. / Median -10.7 dBFS vs stock gib -14.4 dBFS (+3.7 dB); 0 of 4 clips off by more than 4 dB. / Median -10.7 dBFS vs stock death -10. |
| roster | **pass** Mesh, skins, portrait, species and voice all resolve. | **pass** Mesh, skins, portrait, species and voice all resolve. |
| modes | **review** Needs in-game screenshots of every game mode for Jared (add a `live.modes` command to automate). | **review** Needs in-game screenshots of every game mode for Jared (add a `live.modes` command to automate). |
| blender | **fail** No Blender renders yet. Run `portcheck render` first, then look at them before any in-game test. | **fail** No Blender renders yet. Run `portcheck render` first, then look at them before any in-game test. |

## UT3KrallSB vs ut3: Scythe

_port is the cinematic Krall; any pack Krall shares the rig._

| item | port | release pack |
|---|---|---|
| scale | **pass** Idle height 93.0 UU; stock range 84.9-106.0 UU. | **pass** Idle height 91.1 UU; stock range 84.9-106.0 UU. |
| ground | **pass** Idle feet 0.2 UU below the stock floor. Worst anim: RunF is 1.6 UU off stock (lowest point or average footing). | **pass** Idle feet 1.6 UU above the stock floor. Worst anim: WalkB is 3.1 UU off stock (lowest point or average footing). |
| weapons | **review** Gun hand sits up to 0% of height from stock, support hand up to 0% from its stock place on the gun (worst: Idle_Rifle). Gun direction comes from socket coords: check the renders or a live run. | **fail** Gun hand sits up to 28% of height from stock, support hand up to 41% from its stock place on the gun (worst: Crouch_Aimed). Gun direction comes from socket coords: check the renders or a live run. |
| vehicles | **pass** Seat pose (Vehicle_Driving) is 5.3% of height from stock on average (worst frame); worst joint lhand. | **fail** Seat pose (Vehicle_Driving) is 12.3% of height from stock on average (worst frame); worst joint rfoot. |
| timing | **pass** 52 pack animations compared. Feet slide in 0 of the movement loops; 0 gameplay one-shots differ from stock length by more than 10%. | **fail** 84 pack animations compared. Feet slide in 12 of the movement loops; 17 gameplay one-shots differ from stock length by more than 10%. |
| team_skins | **pass** Body skin has 4 of 4 team colours (red, blue, green, gold). | **pass** Body skin has 4 of 4 team colours (red, blue, green, gold). |
| materials | **review** Look at the Blender renders next to the source art; numbers list each skin's material chain and size. | **review** Look at the Blender renders next to the source art; numbers list each skin's material chain and size. |
| utcomp | **pass** Skins are plain textures, which UTComp's bright skins can use directly. | **review** Skins are wrapped materials; the pack has UTComp support code (UT3Efforts.UT3UTCompSupport). Confirm with the live UTComp run. |
| sound | **pass** Median -10.5 dBFS vs stock death -10.4 dBFS (-0.2 dB); 0 of 6 clips off by more than 4 dB. / Median -10.1 dBFS vs stock jump -10.0 dBFS (-0.2 dB); 0 of 6 clips off by more than 4 dB. / Median -10.1 dBFS vs stock jump -10 | **fail** Median -14.3 dBFS vs stock jump -10.0 dBFS (-4.3 dB); 18 of 32 clips off by more than 4 dB. / Median -13.9 dBFS vs stock body -17.6 dBFS (+3.7 dB); 6 of 22 clips off by more than 4 dB. / Median -11.5 dBFS vs stock death  |
| roster | **pass** Mesh, skins, portrait, species and voice all resolve. | **pass** Mesh, skins, portrait, species and voice all resolve. |
| modes | **review** Needs in-game screenshots of every game mode for Jared (add a `live.modes` command to automate). | **review** Needs in-game screenshots of every game mode for Jared (add a `live.modes` command to automate). |
| blender | **fail** No Blender renders yet. Run `portcheck render` first, then look at them before any in-game test. | **fail** No Blender renders yet. Run `portcheck render` first, then look at them before any in-game test. |

## U2MarineSB vs u2: MarineMedium

_the U2 pack has no MarineLight; MarineMedium is nearest._

| item | port | release pack |
|---|---|---|
| scale | **pass** Idle height 90.9 UU; stock range 84.9-106.0 UU. | **pass** Idle height 86.0 UU; stock range 84.9-106.0 UU. |
| ground | **pass** Idle feet 0.2 UU above the stock floor. Worst anim: RunR is 0.2 UU off stock (lowest point or average footing). | **pass** Idle feet 0.7 UU above the stock floor. Worst anim: RunF is 5.8 UU off stock (lowest point or average footing). |
| weapons | **review** Gun hand sits up to 0% of height from stock, support hand up to 0% from its stock place on the gun (worst: Rifle_Burst). Gun direction comes from socket coords: check the renders or a live run. | **fail** Gun hand sits up to 31% of height from stock, support hand up to 24% from its stock place on the gun (worst: Biggun_Burst). Gun direction comes from socket coords: check the renders or a live run. |
| vehicles | **pass** Seat pose (Vehicle_Driving) is 0.2% of height from stock on average (worst frame); worst joint lfoot. | **pass** Seat pose (Vehicle_Driving) is 4.7% of height from stock on average (worst frame); worst joint rknee. |
| timing | **pass** 57 pack animations compared. Feet slide in 0 of the movement loops; 0 gameplay one-shots differ from stock length by more than 10%. | **fail** 80 pack animations compared. Feet slide in 10 of the movement loops; 15 gameplay one-shots differ from stock length by more than 10%. |
| team_skins | **pass** Body skin has 4 of 4 team colours (red, blue, green, gold). | **pass** Body skin has 4 of 4 team colours (red, blue, green, gold). |
| materials | **review** Look at the Blender renders next to the source art; numbers list each skin's material chain and size. | **review** Look at the Blender renders next to the source art; numbers list each skin's material chain and size. |
| utcomp | **pass** Skins are plain textures, which UTComp's bright skins can use directly. | **warn** Skins are wrapped materials and no UTComp support class was found; UTComp bright skins may show the wrong texture. |
| sound | **pass** Median -10.4 dBFS vs stock death -10.4 dBFS (-0.0 dB); 0 of 8 clips off by more than 4 dB. / Median -10.3 dBFS vs stock jump -10.0 dBFS (-0.3 dB); 0 of 4 clips off by more than 4 dB. / Median -9.8 dBFS vs stock pain -9.8 | **fail** Median -21.9 dBFS vs stock jump -10.0 dBFS (-12.0 dB); 2 of 2 clips off by more than 4 dB. / Median -15.1 dBFS vs stock body -17.6 dBFS (+2.5 dB); 0 of 4 clips off by more than 4 dB. / Median -12.0 dBFS vs stock jump -10 |
| roster | **pass** Mesh, skins, portrait, species and voice all resolve. | **pass** Mesh, skins, portrait, species and voice all resolve. |
| modes | **review** Needs in-game screenshots of every game mode for Jared (add a `live.modes` command to automate). | **review** Needs in-game screenshots of every game mode for Jared (add a `live.modes` command to automate). |
| blender | **fail** No Blender renders yet. Run `portcheck render` first, then look at them before any in-game test. | **fail** No Blender renders yet. Run `portcheck render` first, then look at them before any in-game test. |

## UC2LaurenSB vs uc2: Lauren UC2

| item | port | release pack |
|---|---|---|
| scale | **pass** Idle height 91.9 UU; stock range 84.9-106.0 UU. | **warn** Idle height 84.9 UU; stock range 84.9-106.0 UU. |
| ground | **pass** Idle feet 1.0 UU below the stock floor. Worst anim: WalkF is 1.3 UU off stock (lowest point or average footing). | **warn** Idle feet 4.2 UU above the stock floor. Worst anim: RunF is 8.1 UU off stock (lowest point or average footing). |
| weapons | **review** Gun hand sits up to 0% of height from stock, support hand up to 0% from its stock place on the gun (worst: Idle_Rifle). Gun direction comes from socket coords: check the renders or a live run. | **fail** Gun hand sits up to 15% of height from stock, support hand up to 16% from its stock place on the gun (worst: Rifle_Aimed). Gun direction comes from socket coords: check the renders or a live run. |
| vehicles | **pass** Seat pose (Vehicle_Driving) is 1.0% of height from stock on average (worst frame); worst joint lfoot. | **warn** Seat pose (Vehicle_Driving) is 10.1% of height from stock on average (worst frame); worst joint lknee. |
| timing | **pass** 51 pack animations compared. Feet slide in 0 of the movement loops; 0 gameplay one-shots differ from stock length by more than 10%. | **fail** 82 pack animations compared. Feet slide in 11 of the movement loops; 16 gameplay one-shots differ from stock length by more than 10%. 12 anims lack stock notifies (footstep or sound events). |
| team_skins | **pass** Body skin has 4 of 4 team colours (red, blue, green, gold). | **pass** Body skin has 4 of 4 team colours (red, blue, green, gold). |
| materials | **review** Look at the Blender renders next to the source art; numbers list each skin's material chain and size. | **review** Look at the Blender renders next to the source art; numbers list each skin's material chain and size. |
| utcomp | **pass** Skins are plain textures, which UTComp's bright skins can use directly. | **review** Skins are wrapped materials; the pack has UTComp support code (UC2Chars.UC2UTCompSupport, UC2Chars.UC2UTCompMaterials). Confirm with the live UTComp run. |
| sound | **pass** Median -10.5 dBFS vs stock death -10.4 dBFS (-0.1 dB); 0 of 4 clips off by more than 4 dB. / Median -10.0 dBFS vs stock jump -10.0 dBFS (+0.0 dB); 0 of 1 clips off by more than 4 dB. / Median -10.1 dBFS vs stock jump -10 | **fail** Median -14.5 dBFS vs stock jump -10.0 dBFS (-4.5 dB); 9 of 17 clips off by more than 4 dB. / Median -20.7 dBFS vs stock jump -10.0 dBFS (-10.7 dB); 13 of 15 clips off by more than 4 dB. / Median -24.8 dBFS vs stock step  |
| roster | **pass** Mesh, skins, portrait, species and voice all resolve. | **pass** Mesh, skins, portrait, species and voice all resolve. |
| modes | **review** Needs in-game screenshots of every game mode for Jared (add a `live.modes` command to automate). | **review** Needs in-game screenshots of every game mode for Jared (add a `live.modes` command to automate). |
| blender | **fail** No Blender renders yet. Run `portcheck render` first, then look at them before any in-game test. | **fail** No Blender renders yet. Run `portcheck render` first, then look at them before any in-game test. |

## UC2RaidenSB vs uc2: Raiden

| item | port | release pack |
|---|---|---|
| scale | **pass** Idle height 89.0 UU; stock range 84.9-106.0 UU. | **warn** Idle height 82.6 UU; stock range 84.9-106.0 UU. |
| ground | **pass** Idle feet 0.6 UU above the stock floor. Worst anim: RunB is 0.4 UU off stock (lowest point or average footing). | **fail** Idle feet 7.1 UU above the stock floor. Worst anim: RunF is 12.2 UU off stock (lowest point or average footing). |
| weapons | **warn** Gun hand sits up to 12% of height from stock, support hand up to 6% from its stock place on the gun (worst: Rifle_Aimed). Gun direction comes from socket coords: check the renders or a live run. | **fail** Gun hand sits up to 45% of height from stock, support hand up to 44% from its stock place on the gun (worst: Rifle_Aimed). Gun direction comes from socket coords: check the renders or a live run. |
| vehicles | **warn** Seat pose (Vehicle_Driving) is 9.7% of height from stock on average (worst frame); worst joint rhand. | **fail** Seat pose (Vehicle_Driving) is 64.3% of height from stock on average (worst frame); worst joint lfoot. |
| timing | **pass** 51 pack animations compared. Feet slide in 0 of the movement loops; 0 gameplay one-shots differ from stock length by more than 10%. | **fail** 82 pack animations compared. Feet slide in 9 of the movement loops; 16 gameplay one-shots differ from stock length by more than 10%. 12 anims lack stock notifies (footstep or sound events). |
| team_skins | **pass** Body skin has 4 of 4 team colours (red, blue, green, gold). | **pass** Body skin has 4 of 4 team colours (red, blue, green, gold). |
| materials | **review** Look at the Blender renders next to the source art; numbers list each skin's material chain and size. | **review** Look at the Blender renders next to the source art; numbers list each skin's material chain and size. |
| utcomp | **pass** Skins are plain textures, which UTComp's bright skins can use directly. | **review** Skins are wrapped materials; the pack has UTComp support code (UC2Chars.UC2UTCompSupport, UC2Chars.UC2UTCompMaterials). Confirm with the live UTComp run. |
| sound | **pass** Median -10.6 dBFS vs stock death -10.4 dBFS (-0.2 dB); 0 of 5 clips off by more than 4 dB. / Median -9.8 dBFS vs stock jump -10.0 dBFS (+0.2 dB); 0 of 1 clips off by more than 4 dB. / Median -10.0 dBFS vs stock jump -10. | **fail** Median -14.5 dBFS vs stock jump -10.0 dBFS (-4.5 dB); 9 of 17 clips off by more than 4 dB. / Median -20.7 dBFS vs stock jump -10.0 dBFS (-10.7 dB); 13 of 15 clips off by more than 4 dB. / Median -24.8 dBFS vs stock step  |
| roster | **pass** Mesh, skins, portrait, species and voice all resolve. | **pass** Mesh, skins, portrait, species and voice all resolve. |
| modes | **review** Needs in-game screenshots of every game mode for Jared (add a `live.modes` command to automate). | **review** Needs in-game screenshots of every game mode for Jared (add a `live.modes` command to automate). |
| blender | **fail** No Blender renders yet. Run `portcheck render` first, then look at them before any in-game test. | **fail** No Blender renders yet. Run `portcheck render` first, then look at them before any in-game test. |
