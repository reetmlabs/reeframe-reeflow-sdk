# DRAFT: reeflow SDK Licence

> **DRAFT, NOT IN FORCE.** This text is pending review by counsel. It is not
> legal advice and grants nothing until it has been reviewed and adopted.
> No SDK release is published under it before then. Open points for counsel
> are marked **[Counsel]**.

Copyright 2026 Mohammad Armoun. All rights reserved.

## 1. Definitions

- **"SDK"**: the prebuilt reeflow library (`libreeflow.so.*`), its C header
  (`reeflow.h`) and the documentation, as published in a release of the
  reeflow SDK, in object code form only.
- **"Third-Party Components"**: the libraries shipped in the same archive
  under their own licences, listed in `NOTICE` and `THIRD_PARTY.md`, among
  them the FFmpeg libraries under the GNU Lesser General Public License
  version 2.1 or later ("LGPL").
- **"Host Software"**: software that you build that loads or links the SDK,
  such as a video server.
- **"You"**: the person or entity that uses the SDK.

## 2. Grant

Subject to this licence, the copyright holder grants You a worldwide,
non-exclusive, royalty-free licence to:

1. use the SDK, for any purpose, including commercial use;
2. copy the SDK; and
3. redistribute the unmodified SDK, alone or as part of Host Software or its
   packages (for example a Debian package or a container image), provided
   that You keep this licence, `NOTICE`, `THIRD_PARTY.md` and the `LICENSES/`
   directory with it.

**[Counsel]** Whether to allow redistribution "alone", or only as part of
Host Software.

## 3. Restrictions

Except as allowed in section 4 or by applicable law that cannot be waived by
contract, You may not:

1. modify the SDK library or create derivative works of it;
2. decompile, disassemble or otherwise reverse engineer the SDK library;
3. remove or alter any notice of copyright, licence or attribution; or
4. sell the SDK on its own, or charge for it apart from Host Software.

Host Software that only calls the SDK through its published C interface is
not a derivative work of the SDK under this licence, and You may license it
as You choose.

## 4. LGPL libraries and permitted reverse engineering

The SDK library uses the FFmpeg libraries, which are licensed under the LGPL,
by dynamic linking to separate shared libraries shipped beside it. Nothing in
this licence limits Your rights under the LGPL in those libraries.

In particular, as section 6 of the LGPL version 2.1 requires, and despite
section 3:

1. You may replace the LGPL libraries shipped with the SDK with modified or
   other compatible versions of them, and use the SDK with those versions;
2. You may modify Host Software and the combination for Your own use for
   that purpose; and
3. You may reverse engineer the SDK library **to the extent needed to debug
   such modifications** of the LGPL libraries.

The complete corresponding source of the LGPL libraries, as built for each
SDK release, and the scripts used to build them, are published as a release
asset beside that release. **[Counsel]** Whether to also include a written
offer valid for three years.

**[Counsel]** Confirm that section 4 meets LGPL 2.1 section 6 and LGPL 3
section 4 (FFmpeg is "version 2.1 or later"), and whether the carve-out must
also cover the other Third-Party Components.

## 5. Third-Party Components

Third-Party Components are licensed under their own licences, not this one.
Where a Third-Party Component's licence grants You rights this licence would
restrict, that licence prevails for that component.

## 6. No warranty

THE SDK IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.

## 7. Limitation of liability

IN NO EVENT SHALL THE COPYRIGHT HOLDER BE LIABLE FOR ANY CLAIM, DAMAGES OR
OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
FROM, OUT OF OR IN CONNECTION WITH THE SDK OR ITS USE.

**[Counsel]** Jurisdiction-specific limits on disclaimers (consumer law).

## 8. Termination

This licence ends automatically if You breach it and do not cure the breach
within 30 days of notice. Copies of Host Software that You distributed in
compliance before then stay licensed to their recipients. Sections 4 to 7
survive termination.

## 9. Governing law

**[Counsel]** Governing law and venue.

## 10. Versions

The copyright holder may publish new versions of this licence. Each SDK
release is licensed under the version shipped with it.
