#include <Demon.h>

#include <core/Parser.h>
#include <core/MiniStd.h>
#include <crypt/AesCrypt.h>

VOID ParserNew( PPARSER parser, PBYTE Buffer, UINT32 size )
{
    if ( parser == NULL )
        return;

    /* LocalAlloc(0) 的返回值由实现决定；空载荷统一分配 1 字节，保证
     * Original 非空，ParserDestroy 的释放路径始终有效。 */
    parser->Original = Instance->Win32.LocalAlloc( LPTR, size ? size : 1 );
    if ( parser->Original == NULL )
    {
        parser->Buffer = NULL;
        parser->Length = 0;
        parser->Size   = 0;
        return;
    }

    if ( Buffer != NULL && size != 0 )
        MemCopy( parser->Original, Buffer, size );

    parser->Buffer   = parser->Original;
    parser->Length   = size;
    parser->Size     = size;
}

VOID ParserDecrypt( PPARSER parser, PBYTE Key, PBYTE IV )
{
    AESCTX AesCtx = { 0 };

    if ( parser == NULL )
        return;

    AesInit( &AesCtx, Key, IV );
    AesXCryptBuffer( &AesCtx, (PUINT8)parser->Buffer, parser->Length );
}


INT16 ParserGetInt16( PPARSER parser )
{
    INT16 intBytes = 0;

    if ( parser->Length < 2 )
        return 0;

    MemCopy( &intBytes, parser->Buffer, 2 );

    parser->Buffer += 2;
    parser->Length -= 2;

    return intBytes;
}

BYTE ParserGetByte( PPARSER parser )
{
    BYTE intBytes = 0;

    if ( parser->Length < 1 )
        return 0;

    MemCopy( &intBytes, parser->Buffer, 1 );

    parser->Buffer += 1;
    parser->Length -= 1;

    return intBytes;
}


INT ParserGetInt32( PPARSER parser )
{
    INT32 intBytes = 0;

    if ( ! parser )
        return 0;

    if ( parser->Length < 4 )
        return 0;

    MemCopy( &intBytes, parser->Buffer, 4 );

    parser->Buffer += 4;
    parser->Length -= 4;

    if ( ! parser->Endian )
        return ( INT ) intBytes;
    else
        return ( INT ) __builtin_bswap32( intBytes );
}

INT64 ParserGetInt64( PPARSER parser )
{
    INT64 intBytes = 0;

    if ( ! parser )
        return 0;

    if ( parser->Length < 8 )
        return 0;

    MemCopy( &intBytes, parser->Buffer, 8 );

    parser->Buffer += 8;
    parser->Length -= 8;

    if ( ! parser->Endian )
        return ( INT64 ) intBytes;
    else
        return ( INT64 ) __builtin_bswap64( intBytes );
}

BOOL ParserGetBool( PPARSER parser )
{
    INT32 intBytes = 0;

    if ( ! parser )
        return 0;

    if ( parser->Length < 4 )
        return 0;

    MemCopy( &intBytes, parser->Buffer, 4 );

    parser->Buffer += 4;
    parser->Length -= 4;

    if ( ! parser->Endian )
        return intBytes != 0;
    else
        return __builtin_bswap32( intBytes ) != 0;
}

PBYTE ParserGetBytes( PPARSER parser, PUINT32 size )
{
    UINT32 Length  = 0;
    PBYTE  outdata = NULL;

    if ( ! parser )
        return NULL;

    if ( parser->Length < 4 )
        return NULL;

    MemCopy( &Length, parser->Buffer, 4 );
    parser->Buffer += 4;

    if ( parser->Endian )
        Length = __builtin_bswap32( Length );

    /* 长度字段声明超过剩余字节时直接判失败并耗尽解析器：旧代码会让
     * UINT32 的 Length 在 -= 时下溢，后面所有读取都按天文数字偏移。 */
    if ( Length > ( parser->Length - 4 ) )
    {
        parser->Buffer += parser->Length;
        parser->Length  = 0;
        if ( size != NULL )
            *size = 0;
        return NULL;
    }

    outdata = ( PBYTE ) parser->Buffer;
    if ( outdata == NULL )
        return NULL;

    parser->Length -= 4;
    parser->Length -= Length;
    parser->Buffer += Length;

    if ( size != NULL )
        *size = Length;

    return outdata;
}

PCHAR  ParserGetString( PPARSER parser, PUINT32 size )
{
    return ( PCHAR ) ParserGetBytes( parser, size );
}

PWCHAR  ParserGetWString( PPARSER parser, PUINT32 size )
{
    return ( PWCHAR ) ParserGetBytes( parser, size );
}

VOID ParserDestroy( PPARSER Parser )
{
    if ( Parser == NULL )
        return;

    if ( Parser->Original )
    {
        MemSet( Parser->Original, 0, Parser->Size );
        Instance->Win32.LocalFree( Parser->Original );
    }

    /* 长度必须一并清零：否则零长度任务会拿着旧的 Length 从 NULL Buffer
     * 读取（ParserGetX 只检查 Length 不检查 Buffer）。 */
    Parser->Original = NULL;
    Parser->Buffer   = NULL;
    Parser->Length   = 0;
    Parser->Size     = 0;
    Parser->TaskID   = 0;
    Parser->Endian   = FALSE;
}
